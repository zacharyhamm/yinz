#!/usr/bin/env node
// Phone-flow browser checks for the builtin yinz web app (test-only; never shipped).
//
//   node run.mjs <base-url> [--suite=default|sections] [filter]
//                                      password from YINZ_WEB_PASSWORD or one stdin line;
//                                      filter (or YINZ_WEB_BROWSER_FILTER) selects scenario names;
//                                      the sections suite expects the web-sections manifest fixture;
//                                      YINZ_WEB_BROWSER_SHARD=k/n runs every n-th scenario
//   PLAYWRIGHT_BROWSERS_PATH=<dir>     required: the provisioned Playwright Firefox
//
// LIVE (real server): /login and / pages, /static/** assets and module graph,
// POST /api/login, GET /api/session, POST /api/logout and /api/logout-all.
// The phone file preview scenario also uses live /api/history and /api/file.
// The sections suite also uses the live /api/plugins/<id>/status routes and the
// section plugin's frozen /static/plugins/<id>/ modules, except where a scenario withholds
// them to act as a plugin that is down.
// INTERCEPTED (page.route fixtures, labelled `intercepted` below): the agent-data routes
// /api/agents, /api/history, /api/hit, /api/event, /api/tools, /api/usage, /api/prompts and
// /api/agent/*. Each intercepted request first replays its Authorization header against the
// live GET /api/session, so revoked or missing bearers still get the real native 401.
//
// The password, tokens, Authorization headers, login bodies and draft text are never
// printed; failure screenshots (target/web-browser-results/) mask those fields.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, '../../../../..');
const NPM_CI = 'npm ci --prefix yinz-builtins/src/unit/web/browser --ignore-scripts --no-audit --no-fund';
const INSTALL = 'env PLAYWRIGHT_BROWSERS_PATH=<worktree>/target/web-browser node yinz-builtins/src/unit/web/browser/node_modules/playwright/cli.js install firefox';

function setupFailure(message) {
  console.log(`FAIL setup: ${message}`);
  process.exit(2);
}

// ---------------------------------------------------------------------------------------
// Inputs

const baseArg = process.argv[2] || process.env.YINZ_WEB_BASE_URL || '';
let ORIGIN;
try {
  const u = new URL(baseArg);
  if (u.protocol !== 'http:' && u.protocol !== 'https:') throw new Error('scheme');
  ORIGIN = u.origin;
} catch {
  setupFailure('pass the server base URL, e.g. `node run.mjs http://127.0.0.1:PORT` (or YINZ_WEB_BASE_URL).');
}

async function readPassword() {
  if (typeof process.env.YINZ_WEB_PASSWORD === 'string') {
    const p = process.env.YINZ_WEB_PASSWORD;
    delete process.env.YINZ_WEB_PASSWORD; // never inherited by the browser process
    return p;
  }
  if (process.stdin.isTTY) return '';
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  return Buffer.concat(chunks).toString('utf8').replace(/\r?\n$/, '');
}
const PASSWORD = await readPassword();
if (!PASSWORD) setupFailure('provide the web password through YINZ_WEB_PASSWORD or one line on stdin.');

// Playwright's debug channels can echo typed input; never enable them here.
delete process.env.DEBUG;
delete process.env.PWDEBUG;

const BROWSERS = process.env.PLAYWRIGHT_BROWSERS_PATH;
if (!BROWSERS || !path.isAbsolute(BROWSERS)) {
  setupFailure(`PLAYWRIGHT_BROWSERS_PATH must name the absolute provisioned browser directory. Provision it with:\n  ${NPM_CI}\n  ${INSTALL}`);
}
let firefox;
try {
  ({ firefox } = await import('playwright'));
} catch (e) {
  setupFailure(`the test-only playwright package is not installed (${e.code || e.message}). Run from the repository root:\n  ${NPM_CI}`);
}
const executable = firefox.executablePath();
if (!executable || !fs.existsSync(executable)) {
  setupFailure(`Playwright Firefox is missing under ${BROWSERS} (expected ${executable}). Run from the repository root:\n  ${INSTALL}`);
}

function redact(text) {
  let t = String(text ?? '');
  if (PASSWORD) t = t.split(PASSWORD).join('[password]');
  return t.replace(/yzw1_[A-Za-z0-9_-]+/g, 'yzw1_[token]').replace(/Bearer\s+\S+/gi, 'Bearer [token]');
}

// ---------------------------------------------------------------------------------------
// Fixtures for the intercepted agent-data routes (deterministic, mutable per context)

const INTERCEPTED = new Set(['/api/agents', '/api/history', '/api/hit', '/api/event', '/api/tools', '/api/usage', '/api/prompts']);
const intercepted = (pathname) => INTERCEPTED.has(pathname) || pathname.startsWith('/api/agent/');
const AGENT_ID = 'live:dev:7';
const cardSelector = (id) => `.agent-card[data-agent-id="${id}"]`;
const peerSelector = (digit) => `peer-detail:v1:${digit.repeat(64)}`;
const REF7 = { id: AGENT_ID, kind: 'codex', session_id: 'conv-1' };
const REF7B = { id: AGENT_ID, kind: 'codex', session_id: 'conv-2' };
const XSS = (n) => `<img src=x onerror="window.__yinzXss=${n}">`;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const detailHash = (run = 'run-7', tab = 'timeline', id = AGENT_ID) =>
  `#/a/${encodeURIComponent(id)}?${run ? `run=${run}&` : ''}tab=${tab}`;
const FILLER = 'The agent kept working through the change and reported progress in a few longer sentences so phone rows wrap.';

class Fixture {
  constructor() {
    this.latest = 45;
    this.gone = false;
    this.retarget = false;
    this.prompt = 'submitted';
    this.launchInstance = 'browser-instance';
    this.launchProject = 'Review';
    this.launchTrees = [{ path: '/review', branch: null }];
    this.revokeOnPrompt = false;
    this.screenTick = 0;
    this.rows = null; // optional successful list payload, including [] for the empty state
    this.fullReply = null;
    this.readerHtml = null;
    this.header = 'short'; // short | long | absent | wrapped | custom | file
    this.live = {};
    this.usage = null;
    this.toolEvents = null; // tool events for the first /api/tools page
    this.fail = new Map(); // path -> {mode:'abort'|'hold'|'reply', times, matches?, status, headers, body}
    this.held = [];
    this.log = [];
    this.problems = [];
    // Terminal sockets. The listener refuses them with 4403 unless termStream is set,
    // so other terminal scenarios exercise the polling fallback.
    this.termStream = false;
    // Whether an admitted stream grants input, as the SDK's own input route does.
    this.termStreamInput = true;
    // New sockets send nothing until the scenario calls their answer().
    this.termStreamHeld = false;
    this.sockets = [];
  }
  count(pathname, method) {
    return this.log.filter((e) => e.path === pathname && (!method || e.method === method)).length;
  }
  bodies(pathname) {
    return this.log.filter((e) => e.path === pathname && e.body).map((e) => e.body);
  }
  releaseHeld() {
    for (const route of this.held.splice(0)) route.abort('failed').catch(() => {});
  }
}

function row(fx, id, state, extra = {}) {
  const retargeted = fx.retarget && id === AGENT_ID;
  const movedRun = (retargeted || fx.retargetRun) && id === AGENT_ID;
  const defaultStatus = { waiting: 'needs input', busy: 'working', idle: 'idle' }[state];
  const r = {
    id, ref: retargeted ? { ...REF7B } : { id, kind: 'codex', session_id: 'conv-1' },
    session: 'browser-check', current_session: true, pane_id: id.split(':').pop(), pane: id.split(':').pop(), provider: 'codex', state,
    glyph: { waiting: '?', busy: '●', idle: '○' }[state] || '?',
    status: defaultStatus || state,
    tab_group: { id: 0, name: 'Default' },
    host: null, title: `Agent ${id.split(':').pop()}`, activity: 'editing', project: 'yinz',
    branch: 'main', last_reply: { text: 'Done with step 1', truncated: false }, last_hook_at_ms: 1, focused: false,
    selectable: true, suppressed: false, directory: '/w', run: movedRun ? 'run-7b' : `run-${id.split(':').pop()}`,
    wait_needs_a_person: state === 'waiting', source: 'hook', can_prompt: true, prompt_unavailable: null,
    usage_unavailable: null, ...extra,
  };
  if (r.detail_id && r.ref) r.ref = { ...r.ref, id: r.detail_id };
  // Mirror the default agent view for browser tests.
  const source = r.last_reply?.text || '';
  const chars = Array.from(source);
  const preview = chars.slice(0, 160).join('') + (chars.length > 160 || r.last_reply?.truncated ? '…' : '');
  const badges = (r.badges || []).map((b) => `<span class="badge" data-tone="${esc(b.tone || '')}">${esc(b.text)}</span>`).join('');
  const stateMarker = defaultStatus && r.status === defaultStatus ? ` data-redundant-state="${esc(state)}"` : '';
  const name = r.title.trim() ? r.title : r.provider;
  const title = r.pane ? `[${r.pane}] ${name}` : name;
  r.html = `<div class="agent-row" data-state="${esc(r.state)}"><div class="agent-row-heading"><span class="agent-glyph" aria-hidden="true">${esc(r.glyph)}</span><strong class="agent-title">${esc(title)}</strong><span class="agent-status"${stateMarker}>${esc(r.status)}</span></div><div class="agent-meta">${[r.provider, r.model, r.effort, r.project, r.branch].filter((s) => s && s.trim()).map(esc).join(' · ')}</div>${badges ? `<div class="badges">${badges}</div>` : ''}${source.trim() ? `<p class="agent-reply">${esc(preview)}</p>` : ''}</div>`;
  if (r.wrapper) r.html = `<div class="custom-row">${r.html}</div>`;
  return r;
}

function agents(fx) {
  if (fx.rows) return {
    session: fx.session ?? 'browser-check', now_ms: Date.now(),
    counts: fx.counts ?? Object.fromEntries(['waiting', 'busy', 'idle'].map((s) => [s, fx.rows.filter((r) => r.state === s).length])),
    agents: fx.rows,
  };
  return {
    session: 'browser-check', now_ms: Date.now(), counts: { waiting: 1, busy: 1, idle: 1 },
    agents: [
      row(fx, AGENT_ID, 'waiting', { title: `Fix flaky test ${XSS(1)}` }),
      row(fx, 'live:dev:8', 'busy', { focused: true, title: 'Refactor parser' }),
      row(fx, 'live:peer:9', 'idle', {
        current_session: false, session: 'peer', host: 'box', title: 'Peer agent', can_prompt: false,
        prompt_unavailable: `No conversation ID ${XSS(2)}`,
      }),
    ],
  };
}

/** The text of ClientTimeZone::timestamp (yinz-runtime/src/client_time.rs) for these pages, which are in UTC. */
function serverTime(ms) {
  const at = new Date(ms);
  const day = at.getUTCDate();
  const ordinal = (day < 11 || day > 13) && { 1: 'st', 2: 'nd', 3: 'rd' }[day % 10] || 'th';
  const month = ['Jan.', 'Feb.', 'Mar.', 'Apr.', 'May', 'June', 'July', 'Aug.', 'Sept.', 'Oct.', 'Nov.', 'Dec.'][at.getUTCMonth()];
  const minutes = at.getUTCMinutes() ? `:${String(at.getUTCMinutes()).padStart(2, '0')}` : '';
  return `${month} ${day}${ordinal}, ${at.getUTCFullYear()}, ${at.getUTCHours() % 12 || 12}${minutes}${at.getUTCHours() < 12 ? 'am' : 'pm'}`;
}
const time = (rev) => serverTime(rev * 60000);

function ev(run, rev, kind, text, extra = {}) {
  return {
    revision: rev, revisions: [rev], range: null, kind, created_at_ms: rev * 60000, time: time(rev), markdown: text,
    truncated: false, tool_calls: 0, request: { op: 'event', run, revision: rev }, html: `<p>${esc(text)}</p>`, ...extra,
  };
}

function toolsEvent(run, rev) {
  const range = { start: { created_at_ms: (rev - 1) * 60000, revision: rev - 1 }, end: { created_at_ms: (rev + 1) * 60000, revision: rev + 1 }, worker: null };
  return {
    revision: rev, revisions: [], range, kind: 'tools', created_at_ms: rev * 60000, time: time(rev), markdown: '',
    truncated: false, tool_calls: 3, request: { op: 'tools', run, range, before: null },
  };
}

function runEvent(run, rev) {
  if (rev === 30) return toolsEvent(run, rev);
  const kind = rev % 5 === 0 ? 'prompt' : 'message';
  return ev(run, rev, kind, `Message ${rev}. ${kind === 'prompt' ? 'Please continue.' : FILLER}`, rev === 44 ? { truncated: true } : {});
}

function headerFields(fx, run) {
  const long = fx.header === 'long';
  return {
    name: long ? `修正 🧭 ${'longIdentity'.repeat(12)}` : `Fix flaky test ${XSS(3)}`,
    status: 'waiting', location: long ? `/workspace/${'location/'.repeat(12)}` : `dev ${XSS(7)}`, started: '12:00',
    task: long ? `Review the complete mobile conversation and preserve all metadata. ${FILLER}` : 'fix',
    project: long ? 'Mobile conversation project with a long descriptive name' : 'yinz',
    branch: long ? `feature/${'unbroken-branch'.repeat(12)}` : 'main', session_id: 'conv-1', details: `Run: ${run}`,
  };
}

// Production header behavior is covered by web_builtin_production_http.
function headerHtml(fx, header, live) {
  if (fx.header === 'absent') return '';
  const trim = (s) => (typeof s === 'string' ? s.trim() : '');
  const field = (cls, label, value) => `<div class="${cls}"><dt>${label}</dt><dd>${esc(value || '—')}</dd></div>`;
  const identity = live
    ? `<p class="agent-header-identity" data-state="${esc(trim(live.state))}"><span class="agent-header-agent"><span aria-hidden="true" class="agent-header-glyph">${esc(trim(live.glyph))}</span> <strong class="agent-header-provider">${esc(trim(live.provider) || 'agent')}</strong> <span class="agent-header-state">${esc(trim(live.status))}</span>${trim(live.host) ? `<span class="agent-header-host"> @${esc(trim(live.host))}</span>` : ''}</span><span class="agent-header-pane">[${esc(trim(live.pane))}]</span></p>`
    : `<p class="agent-header-identity">${esc(trim(header.status) || 'Agent · —')}</p>`;
  const sessionId = typeof header.session_id === 'string' ? header.session_id : '';
  const [idLabel, id] = sessionId.startsWith('run ') ? ['Run', sessionId.slice(4)]
    : ['Session', sessionId.startsWith('session ') ? sessionId.slice(8) : sessionId];
  const branch = trim(header.branch) === 'no branch' ? '' : trim(header.branch);
  const settings = ['model', 'effort'].map((key) => {
    const value = trim((live ?? header)[key]);
    return value ? field(`agent-header-${key}`, key === 'model' ? 'Model' : 'Effort', value) : '';
  }).join('');
  const markup = `<header class="agent-header">${identity}<dl class="agent-header-fields">${field('agent-header-task', 'Task', trim(live?.activity) || trim(header.task))}${settings}${field('agent-header-project', 'Project', [trim(header.project), branch].filter(Boolean).join(' · '))}${field('agent-header-location', 'Location', trim(header.location))}${field('agent-header-started', 'Started', trim(header.started))}${field('agent-header-id', idLabel, id.trim())}</dl></header>`;
  if (fx.header === 'wrapped') return `<section class="custom-header">${markup}<a href="#custom-information" id="custom-information">Custom information link</a></section>`;
  if (fx.header === 'issue' && live) return `${markup}<a href="${esc(fx.issueHref ?? detailHash(live.run, 'timeline', live.id))}">SW-347</a>`;
  if (fx.header === 'custom') return `<section class="custom-header"><h2>Custom hook output</h2><p>${esc(FILLER.repeat(12))}</p><button type="button" class="button" id="custom-information">Custom information action</button></section>`;
  if (fx.header === 'file') return `${markup}<p><a href="#" data-file-path="docs/guide.md" id="header-file-link">Header guide</a></p>`;
  return markup;
}

function history(fx, q) {
  const requested = q.get('run');
  const agent = q.get('agent');
  const scoped = agent?.startsWith('peer-detail:');
  const matches = scoped ? agents(fx).agents.filter((row) => row.detail_id === agent) : [];
  let live = null;
  if (agent && !fx.gone) {
    if (scoped && matches.length === 1) {
      const { tab_group, tab_group_session, ...selected } = matches[0];
      live = selected;
    } else if (!scoped) {
      live = row(fx, agent, 'waiting', { title: fx.header === 'long' ? headerFields(fx, requested).name : `Fix flaky test ${XSS(1)}`, ...fx.live });
    }
  }
  const run = scoped ? live?.run || requested : agent && (fx.retarget || fx.retargetRun) && requested === 'run-7' ? 'run-7b' : requested;
  const retargeted = run !== requested;
  const before = !retargeted && q.get('before') ? JSON.parse(q.get('before')) : null;
  const after = !retargeted && q.has('after_revision') ? Number(q.get('after_revision')) : null;
  let events;
  let earlier = false;
  let latest = fx.latest;
  if (run === 'run-7') {
    if (before) events = Array.from({ length: 19 }, (_, i) => runEvent(run, i + 1));
    else if (after !== null) events = Array.from({ length: Math.max(0, fx.latest - after + 1) }, (_, i) => runEvent(run, after + i));
    else {
      events = Array.from({ length: fx.latest - 19 }, (_, i) => runEvent(run, 20 + i));
      earlier = true;
    }
  } else if (run === 'run-7b') {
    latest = 3;
    events = after !== null && !retargeted ? [] : [1, 2, 3].map((r) => ev(run, r, 'message', `Retargeted run message ${r}`));
  } else {
    latest = 5;
    events = after !== null ? [] : [1, 2, 3, 4, 5].map((r) => ev(run, r, r === 1 ? 'prompt' : 'message', `Stored ${run} message ${r}`));
  }
  const bound = (r) => (agent ? { ...r, agent } : r);
  const navigation = {
    latest: bound({ op: 'history', run, worker: null, before: null, after_revision: null }),
    received: bound({ op: 'history', run, worker: null, before: null, after_revision: latest + 1 }),
  };
  if (run === 'run-7') navigation.previous = { op: 'history', run: 'run-6', from: null, query: '' };
  if (fx.originRun && run === 'run-6') navigation.origin = { op: 'history', run: fx.originRun };
  // Native delivery replies repeat the newest page's earlier row (conversation_refresh).
  if (earlier || (run === 'run-7' && after !== null)) navigation.earlier = bound({ op: 'history', run, worker: null, before: { created_at_ms: 20 * 60000, revision: 20 }, after_revision: null });
  for (const e of events) {
    if (e.kind === 'tools') continue;
    if (fx.fullReply && e.revision === 44) e.markdown = fx.fullReply;
    e.html = `<p>${esc(e.markdown)}</p>`;
    if (fx.code && e.revision === fx.latest) e.html += `<pre><code>${esc('const complete = '+ 'long_code_token'.repeat(30) + ';\nreturn complete;')}</code></pre>`;
  }
  return {
    run, retargeted, agent_gone: !!agent && !live, live,
    plugin_timeline: fx.timeline?.(events),
    header: headerFields(fx, run),
    events, earlier, next_from: null, previous_run: run === 'run-7' ? 'run-6' : null, origin_run: null, resumable: false,
    activity_ranges: [], navigation, status: '',
    header_html: headerHtml(fx, headerFields(fx, run), live),
    details_html: `<pre class="details">${esc(`Run: ${run}\nProvider: codex`)}</pre>`,
  };
}

/**
 * 80 lines like a real pane read: older output, one wide line, a 124-column
 * box-drawn agent panel and permission prompt, then the question at the bottom.
 */
const SCREEN_LAST = '  2. No';
// 24-bit colors, as agents write them. Every terminal scenario renders them under the
// page's policy, which allows no style attributes.
const SCREEN_RED = [248, 113, 113];
const SCREEN_GREEN = [20, 60, 30];
const SCREEN_COLORS = `\x1b[38;2;${SCREEN_RED.join(';')};48;2;${SCREEN_GREEN.join(';')}m$ cargo test\x1b[0;32m`;
const WIDE_PATH = '/home/dev/projects/yinz/yinz-builtins/assets/plugins/web/static/views/detail-screen-panel.js';
const WIDE_OPTION = "2. Yes, and don't ask again this session for edits under /home/dev/projects/yinz/yinz-builtins (shift+tab)";
const SCREEN_COLUMNS = 124;
const boxed = (lines) => [`╭${'─'.repeat(SCREEN_COLUMNS - 2)}╮`,
  ...lines.map((l) => `│ ${l.padEnd(SCREEN_COLUMNS - 4)} │`), `╰${'─'.repeat(SCREEN_COLUMNS - 2)}╯`];
const WIDE_BLOCK = [
  ...boxed(['✻ Welcome to the agent', `cwd: ${WIDE_PATH}`]),
  ...boxed([`Edit file ${WIDE_PATH}?`, '❯ 1. Yes', `  ${WIDE_OPTION}`, '  3. No, and tell the agent what to do differently (esc)']),
];
const WIDE_START = 50;
function screenOutput(tick) {
  const older = Array.from({ length: 76 }, (_, i) => (i === 0 ? `output line 0 (read ${tick})`
    : i === 40 ? `output line 40 ${'wide-'.repeat(30)}end`
      : i >= WIDE_START && i < WIDE_START + WIDE_BLOCK.length ? WIDE_BLOCK[i - WIDE_START] : `output line ${i}`));
  return [...older, SCREEN_COLORS, '? Allow edit', '  1. Yes', SCREEN_LAST].join('\n');
}

function exactKeys(value, keys) {
  return !!value && typeof value === 'object' && !Array.isArray(value)
    && Object.keys(value).length === keys.length && keys.every((k) => Object.hasOwn(value, k));
}
const validRef = (a) => exactKeys(a, ['id', 'kind', 'session_id']) && ['id', 'kind', 'session_id'].every((k) => typeof a[k] === 'string' && a[k].trim());
const launchPanes = new Map([['codex', '7'], ['muse', 'terminal_7'], ['cursor', 'terminal_9']]);

function agentRoute(fx, entry) {
  const { path: p, body } = entry;
  const invalid = (why) => {
    fx.problems.push(`frontend sent an invalid ${p} body (${why})`);
    return [400, { error: { code: 'invalid', message: 'Invalid request body' } }];
  };
  if (p === '/api/agent/launch-choices' && entry.method === 'GET') {
    if (entry.query.has('project') && entry.query.get('project') !== fx.launchProject) {
      return [400, { error: { code: 'invalid', message: 'Project no longer exists' } }];
    }
    return [200, { server_instance: fx.launchInstance, session: 'browser-check', providers: [...launchPanes.keys()],
      projects: [fx.launchProject], worktrees: entry.query.has('project') ? fx.launchTrees : [] }];
  }
  if (entry.method !== 'POST') return [405, { error: { code: 'method_not_allowed' } }];
  if (p === '/api/agent/launch') {
    if (!/^browser-instance(?:-new)?\.[0-9a-f]{32}$/.test(body?.submission_id)) return invalid('submission id');
    if (!body.submission_id.startsWith(fx.launchInstance + '.')) {
      return [503, { error: { code: 'unavailable', message: 'Launch outcome unknown after restart.' } }];
    }
    const paneId = launchPanes.get(body.kind);
    const { checkout } = body;
    const existing = exactKeys(checkout, ['type', 'path']) && checkout.type === 'existing' && fx.launchTrees.some((tree) => tree.path === checkout.path);
    const created = exactKeys(checkout, ['type', 'branch']) && checkout.type === 'new' && typeof checkout.branch === 'string' && !!checkout.branch.trim();
    if (!paneId || body.project !== fx.launchProject || !(existing || created)) return invalid('checkout');
    return [200, { session: 'browser-check', pane_id: paneId, kind: body.kind }];
  }
  if (p === '/api/agent/dupe' || p === '/api/agent/fork') {
    const fork = p.endsWith('/fork');
    if (!exactKeys(body, fork ? ['agent', 'submission_id', 'kind'] : ['agent', 'submission_id'])
        || !validRef(body.agent) || (fork && body.kind === body.agent.kind)) return invalid('source launch');
    return [200, { session: 'browser-check', pane_id: 'terminal_9', kind: body.kind ?? body.agent.kind }];
  }
  if (p === '/api/agent/launch-status') {
    if (!exactKeys(body, ['submission_id', 'agent']) || !validRef(body.agent)) return invalid('launch identity');
    const original = ['launch', 'dupe', 'fork'].flatMap((op) => fx.bodies('/api/agent/' + op)).find((launch) => launch.submission_id === body.submission_id);
    if (!original || !body.submission_id.startsWith(fx.launchInstance + '.')) {
      return [409, { error: { code: 'target_changed', message: 'The server restarted after this launch.' } }];
    }
    const agent = agents(fx).agents.find((a) => a.current_session && a.pane_id === (original.agent ? 'terminal_9' : launchPanes.get(original.kind))
      && a.ref.id === body.agent.id && a.ref.session_id === body.agent.session_id && a.ref.kind === (original.kind ?? original.agent.kind));
    if (!agent) return [409, { error: { code: 'target_changed', message: 'The original agent changed.' } }];
    return [200, { session: agent.session, pane_id: agent.pane_id, agent: agent.ref }];
  }
  if (p === '/api/agent/destinations') {
    if (!validRef(body?.agent)) return invalid('agent');
    return [200, { current_group: 0, current_tab: 1, allow_new_group: true,
      groups: [{ id: 0, name: 'Default', tabs: [{ id: 1, name: 'Shell', incarnation: 'old' }] },
        { id: 4, name: 'Review', tabs: [{ id: 5, name: 'Shell', incarnation: 'other' }] }] }];
  }
  if (p === '/api/agent/move') {
    const dest = body?.destination;
    if (body.agent?.session_id !== REF7.session_id || dest?.group !== 4 || dest.tab !== 5 || dest.incarnation !== 'other') return invalid('destination');
    fx.live.location = { group: { id: 4, name: 'Review' }, tab: { id: 5, name: 'Shell' } };
    fx.rows = agents(fx).agents.map((row) => row.ref?.id === body.agent.id
      ? { ...row, tab_group: fx.live.location.group } : row);
    return [200, { ok: true }];
  }
  if (p === '/api/agent/close') {
    if (!validRef(body?.agent)) return invalid('agent');
    const { session, agents: rows } = agents(fx);
    const agent = rows.find((a) => a.ref.id === body.agent.id);
    fx.rows = rows.filter((a) => a !== agent);
    fx.gone = fx.rows.length === 0;
    return [200, fx.legacyClose ? { ok: true } : {
      ok: true, session: agent?.tab_group_session ?? agent?.session ?? session, group: agent?.tab_group?.id ?? null,
    }];
  }
  if (p === '/api/agent/prompt') {
    if (!exactKeys(body, ['agent', 'submission_id', 'text']) || !validRef(body.agent)) return invalid('shape');
    if (!UUID.test(body.submission_id) || typeof body.text !== 'string' || !body.text.trim()) return invalid('fields');
    if (fx.prompt === 'rejected') {
      return [200, { response: { outcome: 'rejected', submission_id: body.submission_id, message: `Refused ${XSS(5)}`, prompt_delivery: 'not_sent' } }];
    }
    if (fx.prompt === 'unconfirmed') {
      return [200, { response: { outcome: 'rejected', submission_id: body.submission_id, message: 'Agent has an unresolved pending submission',
        prompt_delivery: 'not_sent', unconfirmed_submission: 'web-earlier.1' } }];
    }
    return [200, { response: { outcome: fx.prompt, submission_id: body.submission_id, acknowledged: true, prompt_delivery: 'started' } }];
  }
  if (p === '/api/agent/discard-submission') {
    if (!exactKeys(body, ['agent', 'submission_id']) || !validRef(body.agent) || body.submission_id !== 'web-earlier.1') return invalid('discard');
    return [200, { response: { outcome: 'ok', submission_id: body.submission_id } }];
  }
  if (p === '/api/agent/question/answer') {
    if (body.submission?.decision) {
      if (!validRef(body.agent) || body.run !== fx.live.run ||
          !exactKeys(body.submission, ['token', 'decision']) ||
          body.submission.token !== fx.live.pending_permission?.token ||
          !['allow', 'deny'].includes(body.submission.decision)) return invalid('permission');
      fx.live.pending_permission = null;
      return [200, { submitted: true }];
    }
    if (!validRef(body?.agent) || body.run !== fx.live.run || body.submission?.token !== fx.live.pending_question?.token) return invalid('question');
    fx.live.pending_question = null;
    return [200, { submitted: true }];
  }
  if (p === '/api/agent/keys') {
    if (!exactKeys(body, ['agent', 'keys']) || !validRef(body.agent) || !Array.isArray(body.keys) || !body.keys.length || body.keys.length > 8) return invalid('shape');
    return [200, { response: { outcome: 'ok', acknowledged: true, message: `keys delivered ${XSS(4)}` } }];
  }
  if (p === '/api/agent/focus') {
    if (!exactKeys(body, ['agent']) || !validRef(body.agent)) return invalid('shape');
    return [200, { ok: true }];
  }
  if (p === '/api/agent/term') {
    if (!validRef(body.agent) || Object.keys(body).some((k) => !['agent', 'after'].includes(k))) return invalid('shape');
    const rows = fx.termRows || 24;
    const cursor = fx.termMouse === 'legacy' ? '1-100' : fx.termMouse ? '1-80' : '1-40';
    let data = '';
    if (!body.after) {
      const output = fx.termRows ? `\x1b[${rows};1H${SCREEN_LAST}` : screenOutput(1).replaceAll('\n', '\r\n');
      data = '\x1b[?2004h\x1b[?1h\x1b[32m' + output + '\x1b[0m\x1b[6n';
    } else if (body.after !== cursor) {
      if (fx.termMouse === 'legacy') data = '\x1b[?1006l\x1b[?2004l\r\nLegacy mouse';
      else if (fx.termMouse) data = '\x1b[?1049h\x1b[HMouse mode\x1b[?1006h\x1b[?1002h';
      else data = '\x1b[?1049l\x1b[?1002l\x1b[?2004h\r\nLegacy mode';
    }
    return [200, { response: { outcome: 'ok', terminal: { snapshot: !body.after, cols: 120, rows,
      supports_kitty_keyboard_protocol: fx.termMouse === true, cursor, data: Buffer.from(data).toString('base64') } } }];
  }
  if (p === '/api/agent/term/input') {
    const mouse = exactKeys(body.data, ['mouse']) && typeof body.data.mouse === 'string';
    if (!validRef(body.agent) || (typeof body.data !== 'string' && !mouse && !exactKeys(body.data, ['bare_key', 'key_modifiers']))) return invalid('shape');
    return [200, { response: { outcome: 'ok' } }];
  }
  return [404, { error: { code: 'not_found' } }];
}

// The native terminal socket (docs/WEB.md#terminal-socket), answered from the same
// frames as the polling route. Each socket records its first message and inputs.
// The first frame carries the socket's input grant, `fx.termStreamInput`.
function termSocket(fx, ws) {
  const socket = { ws, hello: null, inputs: [], input: fx.termStreamInput, closed: false };
  ws.onClose(() => { socket.closed = true; });
  const frame = (after, grant) => {
    const [, reply] = agentRoute(fx, { method: 'POST', path: '/api/agent/term', body: { agent: socket.hello.agent, ...(after && { after }) } });
    const terminal = reply.response.terminal;
    ws.send(JSON.stringify({ type: 'frame', terminal, ...(grant && { input: socket.input }) }));
    return terminal;
  };
  ws.onMessage((text) => {
    let message;
    try {
      message = JSON.parse(text);
    } catch {
      fx.problems.push('terminal socket message is not JSON');
      return;
    }
    if (socket.hello) {
      if (message.type !== 'input' || Object.keys(message).length !== 2) fx.problems.push(`bad terminal socket input ${text.slice(0, 80)}`);
      if (!socket.input) fx.problems.push('input on a stream that did not grant it');
      socket.inputs.push(message.data);
      return;
    }
    socket.hello = message;
    fx.sockets.push(socket);
    if (!exactKeys(message, message.after ? ['token', 'agent', 'after'] : ['token', 'agent'])
        || typeof message.token !== 'string' || !validRef(message.agent)) {
      fx.problems.push(`bad terminal socket hello ${Object.keys(message)}`);
    }
    if (!fx.termStream) {
      ws.close({ code: 4403, reason: 'stream refused' });
      return;
    }
    // After a snapshot the listener sends the read that settles it, even when empty.
    socket.answer = () => {
      const first = frame(message.after, true);
      if (first.snapshot) frame(first.cursor);
    };
    if (!fx.termStreamHeld) socket.answer();
  });
}

function fixtureReply(fx, entry) {
  const q = entry.query;
  switch (entry.path) {
    case '/api/agents': return [200, agents(fx)];
    case '/api/push': return [200, entry.method === 'GET' ? { public_key: 'BAUG' } : {}];
    case '/api/siri/code': return [200, { code: '0123456789abcdef0123456789abcdef' }];
    case '/api/siri/revoke': return [200, {}];
    case '/api/history': return [200, history(fx, q)];
    case '/api/event':
      return [200, {
        header: 'message', markdown: fx.fullReply || 'full', tool: '',
        html: fx.readerHtml ?? `<p>${esc(fx.fullReply || 'The complete message text for revision 44.')}</p>`,
      }];
    case '/api/tools':
      if (q.has('before')) return [200, { header: 'Tools (older)', markdown: '', tool: '', html: '<pre>older tool record</pre>', page: { events: [], navigation: {} } }];
      return [200, {
        header: 'Tools', markdown: '', tool: '', html: '<pre>tool call: cargo test</pre>',
        page: { events: fx.toolEvents ?? [], navigation: { earlier: { op: 'tools', run: q.get('run'), range: JSON.parse(q.get('range')), before: { created_at_ms: 1, revision: 2 } } } },
      }];
    case '/api/usage':
      if (fx.usage) return [200, fx.usage];
      // `display` stands in for the native quota::Display labels the palette shows.
      return [200, {
        usage: { provider: 'codex', status: 'ok', observed_at_ms: 1, plan: null, windows: [{ label: '5h', used_percent: 42, resets_at_ms: null }, { label: '7d', used_percent: 91, resets_at_ms: 2 }], message: null },
        display: { weekly_label: 'Weekly', value: 9, remaining: 9, stale: false, short: '5hr · 58%', other: [], compact: 'Weekly · 9% · 5hr · 58%', reset: '2d left' },
      }];
    case '/api/prompts':
      return [200, { prompts: [{ text: 'Run the tests', description: 'tests' }, { text: 'Commit the change', description: '' }] }];
    default:
      return agentRoute(fx, entry);
  }
}

// Live native calls made on behalf of an intercepted request (never the page's own body).
async function liveFetch(context, pathname, method, headers, data) {
  return context.request.fetch(`${ORIGIN}${pathname}`, { method, headers, data, maxRedirects: 0, timeout: 15000 });
}

const errorCode = (response) => response.json().then((reply) => reply?.error?.code, () => null);

/**
 * Check the bearer with the real server. Every check takes the session store's lock
 * and gives up after 2 s, so a write stalled on a busy disk, such as the one that Log
 * out all makes, answers 503 session_store_unavailable. That says nothing about the
 * bearer: ask again, within a bound. Any other answer is returned as it is.
 */
async function liveSession(context, auth) {
  const deadline = Date.now() + 10000;
  for (;;) {
    const session = await liveFetch(context, '/api/session', 'GET', { ...auth, accept: 'application/json' });
    if (session.status() !== 503 || Date.now() > deadline || await errorCode(session) !== 'session_store_unavailable') return session;
    await pause(100);
  }
}

async function handle(context, route, fx) {
  const req = route.request();
  const u = new URL(req.url());
  let body = null;
  try {
    body = req.postData() ? JSON.parse(req.postData()) : null;
  } catch {
    fx.problems.push(`frontend sent malformed JSON to ${u.pathname}`);
  }
  const entry = { method: req.method(), path: u.pathname, query: u.searchParams, body };
  fx.log.push(entry);
  try {
    const authorization = (await req.allHeaders()).authorization;
    const auth = authorization ? { authorization } : {};
    if (fx.revokeOnPrompt && entry.path === '/api/agent/prompt') {
      // Revoke this bearer for real (live native logout) while the prompt is "in flight".
      const out = await liveFetch(context, '/api/logout', 'POST', { ...auth, 'content-type': 'application/json', origin: ORIGIN }, '{}');
      if (out.status() !== 204) fx.problems.push(`live revocation returned ${out.status()}`);
    }
    const session = await liveSession(context, auth);
    if (session.status() !== 200) {
      if (session.status() !== 401) fx.problems.push(`live session check for ${entry.path} returned ${session.status()} ${await errorCode(session)}`);
      await route.fulfill({ response: session });
      return;
    }
    const fail = fx.fail.get(entry.path);
    if (fail && fail.times > 0 && (!fail.matches || fail.matches(entry))) {
      fail.times -= 1;
      if (fail.mode === 'abort') return await route.abort('failed');
      if (fail.mode === 'hold') {
        fx.held.push(route);
        return undefined;
      }
      return await route.fulfill({
        status: fail.status, headers: { 'content-type': 'application/json', 'cache-control': 'no-store', 'x-yinz-check': 'intercepted', ...(fail.headers || {}) },
        body: JSON.stringify(fail.body),
      });
    }
    const [status, data] = fixtureReply(fx, entry);
    return await route.fulfill({
      status, headers: { 'content-type': 'application/json', 'cache-control': 'no-store', 'x-yinz-check': 'intercepted' }, body: JSON.stringify(data),
    });
  } catch (e) {
    // Routes of closed pages/contexts throw here; anything else is a check defect.
    if (!/closed|Target page|has been closed|Route is already handled/i.test(String(e && e.message))) fx.problems.push(`fixture error on ${entry.path}: ${redact(e.message)}`);
    return undefined;
  }
}

// ---------------------------------------------------------------------------------------
// Browser contexts and page guards

const INIT = `(() => {
  const report = (kind, detail) => { try { window.__yinzCheckReport(kind, String(detail)); } catch {} };
  document.addEventListener('securitypolicyviolation', (e) => report('csp-violation', e.violatedDirective + ' ' + e.blockedURI), true);
  window.addEventListener('error', (e) => {
    const t = e.target;
    if (t && t !== window && t.tagName) report('resource-error', t.tagName + ' ' + (t.src || t.href || ''));
  }, true);
  window.addEventListener('unhandledrejection', (e) => report('unhandledrejection', e.reason && e.reason.message || e.reason));
  const original = window.fetch.bind(window);
  window.__yinzFetches = [];
  window.__yinzOpen = 0;
  window.fetch = function (input, init) {
    let path = '';
    try { path = new URL(typeof input === 'string' ? input : input.url, location.href).pathname; } catch {}
    window.__yinzFetches.push({ m: (init && init.method) || 'GET', p: path });
    window.__yinzOpen += 1;
    let open = true;
    const close = () => { if (open) { open = false; window.__yinzOpen -= 1; } };
    return original(input, init).then((res) => {
      const text = res.text.bind(res);
      res.text = async () => {
        try {
          const body = await text();
          if (window.__yinzHoldResponse === path) {
            window.__yinzHoldResponse = null;
            await new Promise((resolve) => { window.__yinzReleaseResponse = resolve; });
          }
          return body;
        } finally { close(); }
      };
      if (res.status === 204) close();
      return res;
    }, (e) => { close(); throw e; });
  };
})();`;

class Guard {
  constructor() {
    this.problems = [];
    // Console errors a scenario provokes on purpose, and those it has seen.
    this.expected = [];
    this.seen = [];
    // Assets that a scenario withholds on purpose.
    this.withheld = new Set();
  }
  add(text) {
    this.problems.push(redact(text).slice(0, 400));
  }
  expect(pattern) {
    this.expected.push(pattern);
  }
  console(text) {
    if (this.expected.some((pattern) => pattern.test(text))) this.seen.push(redact(text).slice(0, 400));
    else this.add(`console error: ${text}`);
  }
}

let browser;
const contexts = new Set();
const publicRequestStarts = [];
const publicRequestWindowMs = 1500;
const publicRequestWindowLimit = 64;

function isPublicPageOrAsset(pathname) {
  return pathname === '/' || pathname === '/login' || pathname.startsWith('/static/');
}

async function continuePublicRequest(route) {
  // Fresh fixture contexts load the same module graph without a shared cache.
  // Pace that synthetic traffic across contexts below the listener's shared
  // public budget (50 requests/s, burst 100). All responses still come from Yinz.
  for (;;) {
    const now = performance.now();
    while (publicRequestStarts.length && now - publicRequestStarts[0] >= publicRequestWindowMs) {
      publicRequestStarts.shift();
    }
    if (publicRequestStarts.length < publicRequestWindowLimit) {
      publicRequestStarts.push(now);
      return route.continue();
    }
    await pause(Math.ceil(publicRequestStarts[0] + publicRequestWindowMs - now));
  }
}

// Navigating away (e.g. logout to /login) aborts an in-flight web font load with
// NS_BINDING_ABORTED (0x804B0002). requestfailed below tolerates that abort, and
// Firefox also reports it as a console error, which must be tolerated the same way.
const FONT_NAVIGATION_ABORT = /downloadable font: download failed .*status=2152398850 /;

function attachPage(page, guard) {
  page.on('pageerror', (e) => guard.add(`pageerror: ${e.message}`));
  page.on('console', (m) => {
    if (m.type() === 'error' && !FONT_NAVIGATION_ABORT.test(m.text())) guard.console(m.text());
  });
  page.on('response', (r) => {
    const u = new URL(r.url());
    if (u.origin !== ORIGIN || intercepted(u.pathname)) return;
    if (isPublicPageOrAsset(u.pathname) && r.status() >= 400 && !guard.withheld.has(u.pathname)) {
      guard.add(`live ${u.pathname} returned ${r.status()}`);
    }
  });
  page.on('requestfailed', (r) => {
    const u = new URL(r.url());
    const failure = (r.failure() && r.failure().errorText) || '';
    if (u.origin === ORIGIN && u.pathname.startsWith('/static/') && !guard.withheld.has(u.pathname) && !/NS_BINDING_ABORTED/.test(failure)) guard.add(`module/asset load failed: ${u.pathname} ${failure}`);
  });
}

async function openContext(options = {}, activeBrowser = browser) {
  const context = await activeBrowser.newContext({
    viewport: options.viewport || { width: 390, height: 844 },
    colorScheme: options.colorScheme || 'light',
    reducedMotion: 'reduce',
    serviceWorkers: 'block',
    locale: 'en-US',
    timezoneId: 'UTC',
    storageState: options.storageState,
    hasTouch: options.hasTouch,
  });
  contexts.add(context);
  const fx = new Fixture();
  const guard = new Guard();
  await context.exposeBinding('__yinzCheckReport', (_source, kind, detail) => guard.add(`${kind}: ${detail}`));
  await context.addInitScript(INIT);
  await context.route((u) => u.origin === ORIGIN && isPublicPageOrAsset(u.pathname), continuePublicRequest);
  await context.routeWebSocket((u) => u.pathname === '/api/agent/term/socket', (ws) => termSocket(fx, ws));
  await context.route((u) => u.origin === ORIGIN && intercepted(u.pathname)
    && !(options.liveHistory && u.pathname === '/api/history'), (route) => handle(context, route, fx));
  if (options.systemFixtures) {
    await context.route((u) => u.origin === ORIGIN && ['/api/push', '/api/siri/code', '/api/siri/revoke'].includes(u.pathname),
      (route) => handle(context, route, fx));
  }
  context.on('request', (req) => {
    const url = req.url();
    if (url.startsWith('data:') || url.startsWith('blob:') || url === 'about:blank') return;
    let origin = '';
    try {
      origin = new URL(url).origin;
    } catch {
      // unparsable: report below
    }
    if (origin !== ORIGIN) guard.add(`request to a non-same-origin URL: ${url.slice(0, 200)}`);
  });
  context.on('page', (page) => attachPage(page, guard));
  if (options.clock) await context.clock.install();
  const page = await context.newPage();
  return { context, page, fx, guard };
}

// ---------------------------------------------------------------------------------------
// Helpers (bounded waits only)

const pause = (ms) => new Promise((r) => setTimeout(r, ms));

async function textUntil(page, sel, test, what, timeout = 10000) {
  let last = null;
  try {
    return await until(what, async () => {
      last = await textOf(page, sel);
      return last !== null && (typeof test === 'string' ? last.includes(test) : test.test(last));
    }, timeout);
  } catch (e) {
    throw new Error(`${e.message}; ${sel} text was ${last === null ? 'absent' : JSON.stringify(redact(last).slice(0, 160))}`);
  }
}

async function until(what, fn, timeout = 10000) {
  const end = Date.now() + timeout;
  let last = null;
  for (;;) {
    try {
      const v = await fn();
      if (v) return v;
    } catch (e) {
      last = e;
    }
    if (Date.now() > end) throw new Error(`timed out after ${timeout} ms waiting for ${what}${last ? ` (${redact(last.message).slice(0, 200)})` : ''}`);
    await pause(40); // poll interval of a bounded wait
  }
}

function check(condition, message) {
  if (!condition) throw new Error(message);
}

const pathOf = (page) => new URL(page.url()).pathname;
const hashOf = (page) => new URL(page.url()).hash;
const exists = (page, sel) => page.evaluate((s) => !!document.querySelector(s), sel);
const textOf = (page, sel) => page.evaluate((s) => { const e = document.querySelector(s); return e ? e.textContent : null; }, sel);
const valueOf = (page, sel) => page.evaluate((s) => { const e = document.querySelector(s); return e ? e.value : null; }, sel);
const activeId = (page) => page.evaluate(() => (document.activeElement ? document.activeElement.id : ''));
const domClick = (page, sel) => page.evaluate((s) => { const e = document.querySelector(s); if (!e) throw new Error(`missing ${s}`); e.click(); return true; }, sel);
const fetchCount = (page, prefix, method) => page.evaluate(([p, m]) => window.__yinzFetches.filter((f) => f.p.startsWith(p) && (!m || f.m === m)).length, [prefix, method || null]);
const idle = (page) => until('in-page requests to settle', () => page.evaluate(() => window.__yinzOpen === 0));

async function tokenStores(page) {
  return page.evaluate(() => ({
    local: /^yzw1_/.test(localStorage.getItem('yinz.web.v1.token') || ''),
    session: /^yzw1_/.test(sessionStorage.getItem('yinz.web.v1.token') || ''),
  }));
}

const latinFont = '/static/vendor/TerminessNerdFontMono-Regular-latin.woff2';
const extendedFont = '/static/vendor/TerminessNerdFontMono-Regular-extended.woff2';

async function waitForAppFont(page, range = 'U+0-FF') {
  const status = await until(`Terminess subset ${range}`, () => page.evaluate((range) => {
    const face = [...document.fonts].find((f) => f.family.includes('Terminess Nerd Font Mono')
      && f.unicodeRange.toUpperCase() === range);
    // The URL and title can change before the new document's stylesheet arrives.
    if (!face) return document.readyState === 'complete' ? 'missing' : false;
    return ['loaded', 'error'].includes(face.status) && face.status;
  }, range));
  check(status === 'loaded', `Terminess subset ${range} is ${status}`);
}

// A wait that spans a document navigation (request, module graph and first render from the
// debug server) gets Playwright's default 30-second navigation budget, not the 10-second
// in-page default: on a saturated machine a cold app load alone outlasted 10 seconds.
const NAVIGATION_TIMEOUT = 30000;

async function waitLogin(page) {
  await until('the live /login page', () => pathOf(page) === '/login', NAVIGATION_TIMEOUT);
  await until('login.js to start', () => page.evaluate(() => document.title.startsWith('Sign in')), NAVIGATION_TIMEOUT);
  // A fast sign-in can navigate away during the font request, which Firefox reports as a download error.
  await waitForAppFont(page);
}

/** Non-keyboard sign-in helper (keyboard-only sign-in is its own scenario). */
async function signIn(page, { remember = false } = {}) {
  await waitLogin(page);
  await page.focus('#password');
  await page.keyboard.insertText(PASSWORD);
  await page.evaluate((r) => { document.getElementById('remember').checked = r; }, remember);
  await page.click('#login-submit');
  await until('return to the app after sign-in', () => pathOf(page) === '/', NAVIGATION_TIMEOUT);
}

async function openApp(page, hash, { remember = false } = {}) {
  await page.goto(`${ORIGIN}/${hash}`, { waitUntil: 'commit' });
  // An unauthenticated app document schedules its redirect after it loads.
  await until('the sign-in page or authenticated app', async () =>
    pathOf(page) === '/login' || await exists(page, '#app .app'), NAVIGATION_TIMEOUT);
  if (pathOf(page) === '/login') await signIn(page, { remember });
  await until('the authenticated app', () => exists(page, '#app .app'), NAVIGATION_TIMEOUT);
  await waitForAppFont(page);
}

async function openDetail(page, hash = detailHash()) {
  await openApp(page, hash);
  await until('timeline events', () => exists(page, '#timeline .event'));
}

async function chatFilePreview(open) {
  const { page } = await open({ liveHistory: true, viewport: { width: 320, height: 700 } });
  const hash = detailHash('codex:web-native') + '&bind=0';
  await openDetail(page, hash);
  const guide = page.getByRole('link', { name: 'the guide', exact: true });
  await guide.focus();
  await guide.press('Enter');
  const preview = '#sheet-file';
  await textUntil(page, `${preview} pre`, /^First line\n<b>File contents<\/b>\n$/, 'literal file contents');
  // The link's own address cites the line: its text says only "the guide".
  check(await textOf(page, `${preview} h2`) === 'docs/guide & notes.md:2', 'decoded path and line as modal title');
  check(await textOf(page, `${preview} .file-line-cited`) === '<b>File contents</b>\n', 'the cited line is not marked');
  check(!await exists(page, `${preview} pre b`), 'file contents became markup');
  await noHorizontalOverflow(page, 'file preview');
  await page.keyboard.press('Escape');
  await until('file preview closes with Escape', async () => !await exists(page, preview));
  check(await guide.evaluate((link) => document.activeElement === link), 'focus did not return to the file link');
  check(hashOf(page) === hash, 'file preview navigated away from the chat');
  await page.getByRole('link', { name: 'docs/missing.md', exact: true }).click();
  await textUntil(page, `${preview} [role="alert"]`, 'Could not open the file', 'missing file message');
  await page.getByRole('dialog').getByRole('button', { name: 'Close', exact: true }).click();
  await until('file preview closes with Close', async () => !await exists(page, preview));
}

async function readerFilePreview(open) {
  const { page, fx } = await open();
  fx.readerHtml = `<p>${esc(FILLER)}</p>`.repeat(30)
    + '<p><a href="#" data-file-path="docs/guide.md">Reader guide</a></p>';
  const requests = [];
  await page.route((url) => url.origin === ORIGIN && url.pathname === '/api/file', (route) => {
    const request = route.request();
    const body = request.postDataJSON();
    requests.push({ method: request.method(), query: new URL(request.url()).search, body });
    return route.fulfill({ status: 200, json: { text: `File from ${body?.run}`, truncated: false } });
  });

  await openDetail(page);
  await domClick(page, '.event-read');
  const readerBody = page.locator('#sheet-reader .sheet-body');
  const link = readerBody.getByRole('link', { name: 'Reader guide' });
  await link.scrollIntoViewIfNeeded();
  const position = await readerBody.evaluate((node) => node.scrollTop);
  check(position > 0, 'reader did not scroll before preview');
  check(fx.count('/api/event', 'GET') === 1, 'reader did not fetch exactly once');

  await link.click();
  await textUntil(page, '#sheet-file pre', 'File from run-7', 'preview from the initial run');
  check(await readerBody.evaluate((node) => !!node.closest('[inert]')), 'reader remained interactive');
  fx.retarget = true;
  await textUntil(page, '#timeline', 'Retargeted run message 3', 'live timeline switched runs', 15000);
  check(await exists(page, '#sheet-file'), 'retarget closed the reader preview');
  await page.keyboard.press('Escape');
  await until('preview closes and focus returns to the reader link', async () =>
    !await exists(page, '#sheet-file') && await link.evaluate((node) => document.activeElement === node));
  check(await readerBody.evaluate((node) => node.scrollTop) === position, 'preview changed reader scroll position');
  check(fx.count('/api/event', 'GET') === 1, 'reader fetched again after closing the preview');

  await link.press('Enter');
  await textUntil(page, '#sheet-file pre', 'File from run-7', 'preview still uses the reader run after retarget');
  check(requests.length === 2 && requests.every(({ method, query, body }) =>
    method === 'POST' && query === '' && body?.run === 'run-7' && body?.path === 'docs/guide.md'),
  'preview requests did not use the reader run and JSON path');
}

async function openList(page) {
  await openApp(page, '#/');
  await until('agent cards', () => exists(page, 'li.agent-card'));
}

const groupRoute = (session, id) => `#/g/${encodeURIComponent(JSON.stringify([session, id]))}`;

async function switchGroup(page, session, id) {
  const hash = groupRoute(session, id);
  if (hashOf(page) === hash) return;
  if (await exists(page, '#workbench-bar')) {
    // Desktop selects groups from the Tab Groups panel, with no dialog.
    const link = page.locator(`#tab-groups-panel a[href="${hash}"]`);
    await link.click();
    await until('selected group page from the Tab Groups panel', async () =>
      hashOf(page) === hash && await link.getAttribute('aria-current') === 'page' &&
      await link.evaluate((el) => el === document.activeElement) && await exists(page, '.agent-section'));
    return;
  }
  await page.click('#switch-group');
  await page.locator(`#sheet-groups a[href="${hash}"]`).click();
  await until('selected group page', async () =>
    hashOf(page) === hash && await activeId(page) === 'main' && await exists(page, '.agent-section'));
}

async function noInjection(page) {
  const r = await page.evaluate(() => ({ xss: window.__yinzXss, imgs: document.querySelectorAll('img[src="x"]').length }));
  check(r.xss === undefined && r.imgs === 0, `injected markup became DOM (xss=${r.xss}, img=${r.imgs})`);
}

async function noHorizontalOverflow(page, where) {
  const r = await page.evaluate(() => ({ sw: document.documentElement.scrollWidth, cw: document.documentElement.clientWidth, bw: document.body.scrollWidth }));
  check(r.sw <= r.cw && r.bw <= r.cw, `${where}: horizontal overflow (scrollWidth ${r.sw}/${r.bw} > clientWidth ${r.cw})`);
}

async function touchTargets(page, where, scope = 'html', min = 44) {
  const bad = await page.evaluate(({ scope, min }) => {
    const out = [];
    const name = (el) => el.id ? `#${el.id}` : `${el.tagName.toLowerCase()}.${[...el.classList].join('.')}${el.dataset.key ? `[${el.dataset.key}]` : ''}`;
    for (const el of document.querySelector(scope).querySelectorAll('button, a.button, [role=tab], input[type=checkbox]')) {
      const cs = getComputedStyle(el);
      let r = el.getBoundingClientRect();
      if (cs.display === 'none' || cs.visibility === 'hidden' || r.width <= 1 || r.height <= 1) continue;
      if (el.matches('input[type=checkbox]')) {
        const label = el.closest('label') || (el.id && document.querySelector(`label[for="${el.id}"]`));
        if (label) r = label.getBoundingClientRect();
      }
      if (r.height < min || r.width < min) out.push(`${name(el)} ${Math.round(r.width)}x${Math.round(r.height)}`);
    }
    for (const card of document.querySelectorAll('li.agent-card')) {
      const h = card.getBoundingClientRect().height;
      if (h < 56) out.push(`agent card ${card.dataset.agentId} height ${Math.round(h)}`);
    }
    return out;
  }, { scope, min });
  check(!bad.length, `${where}: touch targets too small: ${bad.join(', ')}`);
}

/**
 * Controls clipped horizontally by a scrolling or clipping ancestor, or pushed past the
 * viewport. Vertical scroll regions clip legitimately, so only the horizontal extent is
 * checked. A composer dock wider than its box would scroll its controls sideways.
 */
async function noClippedControls(page, where) {
  const bad = await page.evaluate(() => {
    const out = [];
    const name = (el) => el.id ? `#${el.id}` : `${el.tagName.toLowerCase()}.${[...el.classList].join('.')}${el.dataset.key ? `[${el.dataset.key}]` : ''}`;
    for (const el of document.querySelectorAll('button, a.button, [role=tab], input[type=checkbox], textarea')) {
      const cs = getComputedStyle(el);
      const r = el.getBoundingClientRect();
      if (cs.display === 'none' || cs.visibility === 'hidden' || r.width <= 1 || r.height <= 1) continue;
      if (r.left < -1 || r.right > innerWidth + 1) out.push(`${name(el)} ${Math.round(r.left)}..${Math.round(r.right)} outside the ${innerWidth}px viewport`);
      for (let a = el.parentElement; a && a !== document.documentElement; a = a.parentElement) {
        const s = getComputedStyle(a);
        if (s.overflowX === 'visible' && s.overflowY === 'visible') continue;
        const box = a.getBoundingClientRect();
        const left = box.left + a.clientLeft;
        const right = left + a.clientWidth;
        if (r.left < left - 1 || r.right > right + 1) {
          out.push(`${name(el)} ${Math.round(r.left)}..${Math.round(r.right)} clipped by ${name(a)} ${Math.round(left)}..${Math.round(right)}`);
          break;
        }
      }
    }
    for (const dock of document.querySelectorAll('.composer-dock')) {
      if (dock.scrollWidth > dock.clientWidth) out.push(`composer dock scrollWidth ${dock.scrollWidth} > clientWidth ${dock.clientWidth}`);
    }
    return out;
  });
  check(!bad.length, `${where}: clipped controls: ${bad.join(', ')}`);
}

/** Wait until a sheet exists and holds focus, so its Escape/Tab handler is attached. */
async function sheetReady(page, id, what) {
  await until(what, () => page.evaluate((s) => { const n = document.getElementById(s); return !!n && n.contains(document.activeElement); }, id));
}

async function tabUntil(page, id, { max = 40, shift = false } = {}) {
  for (let i = 0; i < max; i += 1) {
    if ((await activeId(page)) === id) return;
    await page.keyboard.press(shift ? 'Shift+Tab' : 'Tab');
  }
  check((await activeId(page)) === id, `keyboard focus never reached #${id}`);
}

async function focusInside(page, sheet) {
  return page.evaluate((s) => { const n = document.getElementById(s); return !!n && n.contains(document.activeElement); }, sheet);
}

async function assertTrap(page, sheet, presses = 7) {
  for (const key of ['Tab', 'Shift+Tab']) {
    for (let i = 0; i < presses; i += 1) {
      await page.keyboard.press(key);
      check(await focusInside(page, sheet), `${key} moved focus out of #${sheet}`);
    }
  }
}

async function scrollState(page) {
  return page.evaluate(() => {
    const el = document.getElementById('timeline');
    const bottomGap = el.scrollHeight - el.scrollTop - el.clientHeight;
    return { atBottom: bottomGap < 32, bottomGap, top: el.scrollTop, overflow: el.scrollHeight > el.clientHeight + 100 };
  });
}

/** Stop natural time a little ahead of the page clock (pauseAt cannot move backwards). */
async function pauseClock(context, page) {
  await context.clock.pauseAt(await page.evaluate(() => Date.now() + 1000));
}

async function nextFrame(page) {
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true)))));
}

async function revokeLive(page) {
  // Real native revocation of this tab's bearer; the token never leaves the page.
  const status = await page.evaluate(async () => {
    const t = sessionStorage.getItem('yinz.web.v1.token') || localStorage.getItem('yinz.web.v1.token');
    const r = await fetch('/api/logout', { method: 'POST', headers: { Authorization: `Bearer ${t}`, 'Content-Type': 'application/json' }, body: '{}' });
    return r.status;
  });
  check(status === 204, `live logout returned ${status}`);
}

async function terminalFits(page, content = '2. No') {
  await textUntil(page, '.xterm-rows', content, 'terminal populated before measuring the grid');
  await until('native terminal grid fits the panel width', () => page.evaluate(() => {
    const grid = document.querySelector('.xterm-screen')?.getBoundingClientRect();
    const stage = document.querySelector('.term-stage')?.getBoundingClientRect();
    const scroll = document.querySelector('.screen-scroll');
    // Readable text on a phone may be wider than the panel, which then scrolls sideways.
    const readable = document.querySelector('#term-text-size')?.textContent === 'Fit width';
    return grid?.width > 0 && getComputedStyle(document.querySelector('.xterm-rows')).fontFamily.includes('Terminess Nerd Font Mono')
      && Math.abs(grid.left - stage.left) < 1 && Math.abs(grid.right - stage.right) < 1
      && readable === scroll.scrollWidth > scroll.clientWidth + 1;
  }));
}

/** The size in px at which the terminal's text is drawn, after scaling. */
const terminalText = (page) => page.evaluate(() => {
  const host = document.querySelector('.term-host');
  return parseFloat(getComputedStyle(document.querySelector('.xterm-rows')).fontSize) * host.getBoundingClientRect().width / host.offsetWidth;
});

async function waitPolls(page, fx, n = 2) {
  const start = fx.count('/api/history');
  await until(`${n} more tail polls`, () => fx.count('/api/history') >= start + n, 15000);
}

// ---------------------------------------------------------------------------------------
// Scenarios

const results = [];
const RESULTS_DIR = path.join(REPO, 'target', 'web-browser-results');

// `--suite=sections` runs the plugin-section scenarios against the builtin app with the
// section plugin.
const OPTIONS = process.argv.slice(3);
const SUITE = (OPTIONS.find((arg) => arg.startsWith('--suite=')) || '--suite=default').slice('--suite='.length);
if (!['default', 'sections'].includes(SUITE)) setupFailure(`unknown suite ${SUITE}`);
const FILTER = OPTIONS.find((arg) => !arg.startsWith('--')) || process.env.YINZ_WEB_BROWSER_FILTER || '';
// YINZ_WEB_BROWSER_SHARD=k/n runs every n-th scenario starting at k (1-based), so a
// long suite can be split into runs that each fit a tool or CI timeout.
const SHARD = (() => {
  const text = process.env.YINZ_WEB_BROWSER_SHARD || '';
  if (!text) return null;
  const m = /^(\d+)\/(\d+)$/.exec(text);
  if (!m || +m[1] < 1 || +m[1] > +m[2]) setupFailure('YINZ_WEB_BROWSER_SHARD must be k/n with 1 <= k <= n');
  return { index: +m[1] - 1, count: +m[2] };
})();
let scenarioIndex = 0;

async function scenario(name, fn, launchOptions) {
  if (FILTER && !name.includes(FILTER)) return;
  const index = scenarioIndex;
  scenarioIndex += 1;
  if (SHARD && index % SHARD.count !== SHARD.index) return;
  const started = Date.now();
  const opened = [];
  let isolatedBrowser;
  const open = async (options) => {
    const c = await openContext(options, isolatedBrowser);
    opened.push(c);
    return c;
  };
  let error = null;
  try {
    if (launchOptions) isolatedBrowser = await firefox.launch({ headless: true, ...launchOptions });
    await fn(open);
  } catch (e) {
    error = redact(e && e.message ? e.message : e);
  }
  const problems = opened.flatMap((c) => [...c.guard.problems, ...c.fx.problems.map(redact)]);
  if (!error && problems.length) error = problems.join('; ');
  else if (error && problems.length) error += ` [also: ${problems.join('; ')}]`;
  if (error && fs.existsSync(path.join(REPO, 'target'))) {
    const c = opened[opened.length - 1];
    try {
      fs.mkdirSync(RESULTS_DIR, { recursive: true });
      const p = c && c.context.pages().at(-1);
      if (p) {
        await p.screenshot({
          path: path.join(RESULTS_DIR, `${name.replace(/\W+/g, '_')}.png`), timeout: 5000,
          mask: ['#password', '#composer-input', '.submission-text', '.prompt-text'].map((s) => p.locator(s)),
        });
      }
    } catch {
      // screenshots are optional
    }
  }
  for (const c of opened) {
    c.fx.releaseHeld();
    await c.context.close().catch(() => {});
    contexts.delete(c.context);
  }
  await isolatedBrowser?.close();
  const seconds = (Date.now() - started) / 1000;
  results.push({ name, ok: !error, error, seconds });
  // The elapsed time shows which scenarios dominate the suite's nextest budget.
  console.log(`${error ? 'FAIL' : 'PASS'} ${name} (${seconds.toFixed(1)}s)${error ? `: ${error}` : ''}`);
}

async function keyboardLogin(open) {
  const { context, page } = await open();
  await page.goto(`${ORIGIN}/${detailHash()}`);
  await waitLogin(page);
  await noHorizontalOverflow(page, 'login 390px');
  await tabUntil(page, 'password', { max: 4 });
  await page.keyboard.type(PASSWORD);
  await page.keyboard.press('Tab');
  check((await activeId(page)) === 'label', 'Tab from password did not reach the device label');
  await page.keyboard.type('Browser check');
  await page.keyboard.press('Tab');
  check((await activeId(page)) === 'remember', 'Tab from label did not reach Remember');
  await page.keyboard.press('Tab');
  check((await activeId(page)) === 'login-submit', 'Tab from Remember did not reach Sign in');
  await page.keyboard.press('Enter');
  await until('the saved detail route after sign-in', () => pathOf(page) === '/' && hashOf(page) === detailHash());
  await until('timeline events', () => exists(page, '#timeline .event'));
  check(!page.url().includes(PASSWORD), 'password appeared in a URL');
  const stores = await tokenStores(page);
  check(stores.session && !stores.local, `session-only sign-in stored token in ${JSON.stringify(stores)}`);
  // Repeated entry: a reload with the stored token goes straight to the app.
  const visited = [];
  page.on('framenavigated', (f) => { if (f === page.mainFrame()) visited.push(new URL(f.url()).pathname); });
  await page.goto(`${ORIGIN}/#/`);
  await page.reload();
  await until('agent list after reload', () => exists(page, 'li.agent-card'));
  check(!visited.includes('/login'), 'reload with a stored token visited /login');
  // A new tab does not share a session-only token.
  const tab = await context.newPage();
  await tab.goto(`${ORIGIN}/`);
  await waitLogin(tab);
}

async function rememberedLogin(open) {
  const { context, page } = await open();
  await page.goto(`${ORIGIN}/`);
  await waitLogin(page);
  await page.focus('#password');
  await page.keyboard.insertText('not the password');
  await page.click('#login-submit');
  await until('wrong-password status', async () => (await textOf(page, '#login-status')).includes('Wrong password'));
  check(await page.evaluate(() => document.getElementById('login-status').classList.contains('status-error')), 'wrong password not marked as an error');
  check((await valueOf(page, '#password')) === '', 'password field not cleared after a failed attempt');
  await page.focus('#remember');
  await page.keyboard.press('Space');
  check(await page.evaluate(() => document.getElementById('remember').checked), 'Space did not check Remember');
  await page.focus('#password');
  await page.keyboard.insertText(PASSWORD);
  await page.keyboard.press('Enter');
  await until('agent list after remembered sign-in', async () => pathOf(page) === '/' && exists(page, 'li.agent-card'));
  const stores = await tokenStores(page);
  check(stores.local && !stores.session, `remembered sign-in stored token in ${JSON.stringify(stores)}`);
  for (const target of [await context.newPage(), (await open({ storageState: await context.storageState() })).page]) {
    const visited = [];
    target.on('framenavigated', (f) => { if (f === target.mainFrame()) visited.push(new URL(f.url()).pathname); });
    await target.goto(`${ORIGIN}/`);
    await until('agent list for a remembered device', () => exists(target, 'li.agent-card'));
    check(!visited.includes('/login'), 'remembered device was sent to /login');
  }
}

async function resumeLastView(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 844 } });
  await openApp(page, detailHash(), { remember: true });
  await page.click('#tab-details');
  const details = detailHash('run-7', 'details');
  await until('Details recorded in the URL', () => hashOf(page) === details);
  await page.goto(`${ORIGIN}/`);
  await until('bare launch restores Details', () => hashOf(page) === details && exists(page, '#tab-details[aria-selected="true"]'));
  await page.goto(`${ORIGIN}/#/`);
  await until('explicit home opens Agents', () => hashOf(page) === groupRoute('browser-check', 0) && exists(page, cardSelector(AGENT_ID)));
  await page.goto(`${ORIGIN}/${groupRoute('peer', 0)}`);
  await until('explicit group wins', () => exists(page, cardSelector('live:peer:9')));
  await page.goto(`${ORIGIN}/`);
  await until('bare launch restores the group', () => hashOf(page) === groupRoute('peer', 0) && exists(page, cardSelector('live:peer:9')));
  await openDetail(page);
  fx.rows = [row(fx, 'live:dev:8', 'busy')];
  await page.goto(`${ORIGIN}/`);
  await until('gone agent falls back to Agents', () => hashOf(page) === groupRoute('browser-check', 0) && exists(page, cardSelector('live:dev:8')));
}

async function startDuringResume(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 844 } });
  await openApp(page, detailHash(), { remember: true });
  await page.locator('#timeline .event').first().waitFor();
  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  await page.goto(`${ORIGIN}/`);
  await until('initial Agents read held', () => fx.held.length === 1);
  await page.click('#start-agent');
  const sheet = page.locator('#sheet-start');
  await sheet.getByLabel('Provider').selectOption('codex');
  await sheet.getByLabel('Project').selectOption('Review');
  const filter = sheet.getByRole('searchbox');
  await filter.fill('topic-draft');
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  await until('Agents selects the default group behind Start', () => hashOf(page) === groupRoute('browser-check', 0));
  check(await sheet.isVisible() && await filter.inputValue() === 'topic-draft', 'delayed resume interrupted Start');
}

async function phoneLayout(open, width) {
  const { page, fx } = await open({ viewport: { width, height: width === 320 ? 640 : 844 } });
  await page.goto(`${ORIGIN}/`);
  await waitLogin(page);
  await noHorizontalOverflow(page, `login ${width}px`);
  await touchTargets(page, `login ${width}px`);
  await noClippedControls(page, `login ${width}px`);
  await signIn(page);
  await until('agent cards', () => exists(page, 'li.agent-card'));
  check(await page.locator('.agent-section').count() === 1, 'the list rendered multiple groups');
  await noHorizontalOverflow(page, `list ${width}px`);
  await touchTargets(page, `list ${width}px`);
  await noClippedControls(page, `list ${width}px`);
  await switchGroup(page, 'peer', 0);
  check((await textOf(page, cardSelector('live:peer:9'))).includes('session peer'), 'peer session chip missing');
  check(!(await exists(page, cardSelector(AGENT_ID))), 'the serving session appeared on the peer page');
  await switchGroup(page, 'browser-check', 0);
  // Agent titles arrive as server-escaped row html; the title also reaches toasts as text.
  check((await textOf(page, cardSelector(AGENT_ID))).includes('<img src=x'), 'escaped title text not shown');
  await domClick(page, 'li.agent-card[data-agent-id="live:dev:7"] .quick-key[data-key="1"]');
  await until('quick key request', () => fx.count('/api/agent/keys') === 1);
  const keys = fx.bodies('/api/agent/keys')[0];
  check(JSON.stringify(keys) === JSON.stringify({ agent: REF7, keys: ['1'] }), 'quick key body mismatch');
  await until('quick key toast', async () => (await textOf(page, '#toast')).includes('keys delivered <img'));
  await noInjection(page);
  await domClick(page, '#menu-button');
  // The sheet takes focus in the same commit that creates it, so it can already hold
  // focus the first time it is seen.
  const opened = await until('menu sheet', () => page.evaluate(() => {
    const n = document.getElementById('sheet-menu');
    return n ? { inside: n.contains(document.activeElement) } : null;
  }));
  check(opened.inside, 'focus was outside the menu sheet when it appeared');
  await noHorizontalOverflow(page, `menu sheet ${width}px`);
  await touchTargets(page, `menu sheet ${width}px`);
  await noClippedControls(page, `menu sheet ${width}px`);
  await sheetReady(page, 'sheet-menu', 'focus inside the menu sheet');
  await page.keyboard.press('Escape');
  await until('menu closed', async () => !(await exists(page, '#sheet-menu')));
  await page.evaluate((h) => { location.hash = h; }, detailHash());
  await until('timeline events', () => exists(page, '#timeline .event'));
  await until('composer', () => exists(page, '#composer-input'));
  for (const tab of ['timeline', 'term', 'details']) {
    await domClick(page, `#tab-${tab}`);
    await until(`${tab} panel`, async () => (await page.evaluate((t) => document.getElementById(`tab-${t}`).getAttribute('aria-selected'), tab)) === 'true' && exists(page, `#panel-${tab}`));
    if (tab === 'term') await terminalFits(page);
    if (tab === 'details') await until('details content', () => exists(page, '#details'));
    await noHorizontalOverflow(page, `detail ${tab} ${width}px`);
    await touchTargets(page, `detail ${tab} ${width}px`);
    await noClippedControls(page, `detail ${tab} ${width}px`);
  }
  check((await textOf(page, '#detail-header-html')).includes('<img src=x'), 'escaped header text not shown');
  await noInjection(page);
}

async function iphoneScreenKeys(open, customKeys) {
  const { page, fx } = await open({ viewport: { width: 393, height: 852 } });
  // A continuation must arrive even when the next ordinary poll is a minute away.
  await page.addInitScript((keys) => {
    document.addEventListener('readystatechange', () => {
      const node = document.getElementById('yinz-config');
      if (document.readyState === 'interactive' && node) {
        const config = JSON.parse(node.textContent);
        node.textContent = JSON.stringify({ ...config, ...(keys && { quick_keys: keys }),
          poll: { ...config.poll, screen_ms: 60000 } });
      }
    });
  }, customKeys);
  await openDetail(page);
  const readPath = '/api/agent/term';
  fx.fail.set(readPath, { mode: 'hold', times: customKeys ? 4 : 3 });
  await page.click('#tab-term');
  await until('empty terminal mounted with snapshot in flight', async () =>
    fx.held.length === 1 && await exists(page, '.xterm-rows'));
  check(!(await textOf(page, '.xterm-rows')).trim(), 'terminal already had output before the snapshot');
  const [, reply] = agentRoute(fx, { method: 'POST', path: readPath, body: fx.bodies(readPath)[0] });
  const frame = reply.response.terminal;
  const bytes = Buffer.from(frame.data, 'base64');
  const split = bytes.lastIndexOf(SCREEN_LAST);
  check(split > 0, 'fixture is missing its final line');
  const fulfillPart = (part) => fx.held.shift().fulfill({ status: 200, json: { response: {
    outcome: 'ok', terminal: { ...frame, ...part },
  } } });
  await fulfillPart({ snapshot_continues: true, cursor: 'snapshot:1', data: bytes.subarray(0, split).toString('base64') });
  await until('continuation in flight', () => fx.held.length === 1);
  check(fx.bodies(readPath)[1].after === 'snapshot:1', 'continuation requested with wrong cursor');
  await textUntil(page, '.xterm-rows', '1. Yes', 'first snapshot part rendered');
  check(await page.locator('.screen-keys .quick-key').first().isDisabled(), 'input enabled before final part');
  await fulfillPart({ snapshot: false, data: bytes.subarray(split).toString('base64') });
  await textUntil(page, '.xterm-rows', '2. No', 'terminal populated before measuring and photographing keys');
  check((await textOf(page, '.xterm-rows')).includes('1. Yes'), 'final part cleared the first part');
  const quickKey = page.locator('.screen-keys .quick-key').first();
  await until('live cursor poll in flight', () => fx.held.length === 1);
  check(fx.bodies(readPath).at(-1).after === frame.cursor, 'wrong live cursor');
  check(await quickKey.isDisabled(), 'input enabled at snapshot capture offset');
  await page.locator('.xterm-helper-textarea').focus();
  await page.keyboard.type('ignored');
  if (customKeys) {
    await fulfillPart({ snapshot: true, cursor: 'replacement', data: frame.data });
    await until('replacement snapshot catch-up', () => fx.held.length === 1);
    check(fx.bodies(readPath).at(-1).after === 'replacement', 'wrong replacement cursor');
    check(await quickKey.isDisabled(), 'replacement snapshot released input');
  }
  const delta = customKeys ? '' : '\r\nDialog updated';
  await fulfillPart({ snapshot: false, data: Buffer.from(delta).toString('base64') });
  await until('input enabled after live delta', () => quickKey.isEnabled());
  if (delta) await textUntil(page, '.xterm-rows', 'Dialog updated', 'updated dialog rendered');
  const { header } = await detailGeometry(page);
  check(header <= 96, `393px collapsed header is ${header}px tall`);
  const keys = await page.locator('.screen-keys .quick-key').evaluateAll((buttons) => buttons.map((button) => {
    const box = button.getBoundingClientRect();
    const range = document.createRange();
    range.selectNodeContents(button);
    const label = range.getBoundingClientRect();
    return { key: button.dataset.key, top: box.top, labelFits: label.left >= box.left && label.right <= box.right };
  }));
  const expected = customKeys || ['1', '2', '3', 'enter', 'esc', 'up', 'down'];
  check(JSON.stringify(keys.map((k) => k.key)) === JSON.stringify(expected), 'wrong Screen quick keys');
  check(keys.every((k) => k.top === keys[0].top && k.labelFits), `393px key row: ${JSON.stringify(keys)}`);
  await touchTargets(page, '393px Screen');
  await noHorizontalOverflow(page, '393px Screen');
  await noClippedControls(page, '393px Screen');
  fs.mkdirSync(RESULTS_DIR, { recursive: true });
  await page.screenshot({ path: path.join(RESULTS_DIR, `screen-393-${keys.length}-keys.png`), mask: [page.locator('#composer-input')] });
  // Term says that typing was lost, and takes keys again after a pause.
  await textUntil(page, '#term-state', 'Some keys were not sent. Check the line.', 'the typing lost during catch-up');
  await page.click('.screen-keys [data-key="enter"]');
  await until('Screen Enter delivered', () => fx.count('/api/agent/keys') === 1);
  check(fx.count('/api/agent/term/input') === 0, 'keyboard input leaked during catch-up');
  check(JSON.stringify(fx.bodies('/api/agent/keys')[0]) === JSON.stringify({ agent: REF7, keys: ['enter'] }),
    'Screen Enter sent the wrong key or target');
}

async function detailGeometry(page) {
  return page.evaluate(() => {
    const height = (s) => document.querySelector(s)?.getBoundingClientRect().height || 0;
    return { width: innerWidth, height: innerHeight, dark: matchMedia('(prefers-color-scheme: dark)').matches,
      header: height('#detail-header'), timeline: height('#timeline'), composer: height('.composer-dock'),
      safeTop: parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--safe-top')),
      safeBottom: parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--safe-bottom')) };
  });
}

async function headerCharacterization(open, width, scheme) {
  const height = width === 320 ? 640 : 844;
  const { page, fx } = await open({ viewport: { width, height }, colorScheme: scheme });
  await openDetail(page);
  await page.emulateMedia({ colorScheme: scheme });
  for (const variant of ['short', 'long']) {
    fx.header = variant;
    await fixturePoll(page, fx);
    await until('default header and idle composer', () => exists(page, '#detail-header-html .agent-header-fields'));
    await until('usage column', () => exists(page, '#usage .usage-value'));
    await page.emulateMedia({ colorScheme: scheme });
    await nextFrame(page);
    const metrics = await detailGeometry(page);
    check(metrics.width === width && metrics.height === height && metrics.dark === (scheme === 'dark'), 'incorrect characterization viewport/theme');
    console.log(`CHARACTERIZATION ${variant} ${scheme} ${JSON.stringify(metrics)}`);
    fs.mkdirSync(RESULTS_DIR, { recursive: true });
    fs.writeFileSync(path.join(RESULTS_DIR, `baseline-${width}-${scheme}-${variant}.json`), JSON.stringify(metrics, null, 2));
  }
}

async function setDocumentHidden(page, hidden) {
  return page.evaluate((h) => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => h });
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (h ? 'hidden' : 'visible') });
    document.dispatchEvent(new Event('visibilitychange'));
    return window.__yinzFetches.filter((f) => f.p.startsWith('/api/')).length;
  }, hidden);
}

// Reuse the app's foreground refresh path, then wait for completed fixture data.
async function refreshFixture(page, fx, pathname) {
  await idle(page);
  const before = fx.count(pathname);
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await until(`completed ${pathname} fixture refresh`, async () => fx.count(pathname) > before && await page.evaluate(() => window.__yinzOpen === 0));
}

async function fixturePoll(page, fx, pathname = '/api/history') {
  await refreshFixture(page, fx, pathname);
  await nextFrame(page);
}

async function disclosure(page, open, activation = 'click') {
  if (activation === 'click') await page.click('#detail-information-toggle');
  else {
    await page.focus('#detail-information-toggle');
    await page.keyboard.press(activation);
  }
  await until(`agent information ${open ? 'shown' : 'hidden'}`, () => page.evaluate((expected) => {
    const button = document.getElementById('detail-information-toggle');
    const region = document.getElementById(button.getAttribute('aria-controls'));
    return button.getAttribute('aria-expanded') === String(expected) && region.hidden === !expected
      && button.getAttribute('aria-label') === `${expected ? 'Hide' : 'Show'} agent information`;
  }, open));
  await nextFrame(page);
  check(await activeId(page) === 'detail-information-toggle', 'disclosure activation lost focus');
}

/**
 * The Right Inspector at 720px and wider. Closed, it has no box and nothing in the
 * accessibility tree; open, it shows the Info panel. The toggle always names it.
 */
async function expectInspector(page, open, what = `inspector ${open ? 'open' : 'closed'}`) {
  await until(what, () => page.evaluate((expected) => {
    const toggle = document.getElementById('inspector-toggle');
    const aside = document.getElementById('detail-inspector');
    if (!toggle || !aside || document.getElementById('detail-information') || document.getElementById('tab-details')) return false;
    const display = getComputedStyle(aside).display;
    return toggle.getAttribute('aria-expanded') === String(expected) && toggle.getAttribute('aria-controls') === aside.id
      && toggle.getAttribute('aria-label') === `${expected ? 'Hide' : 'Show'} inspector`
      && aside.hidden === !expected && (display === 'none') === !expected
      && (!expected || document.getElementById('inspector-tab-info')?.getAttribute('aria-selected') === 'true'
        && !!document.getElementById('inspector-panel-info'));
  }, open));
  check(await page.getByRole('complementary', { name: 'Inspector' }).count() === (open ? 1 : 0),
    `${what}: the inspector's accessibility exposure does not match`);
}

/** Open or close the inspector: the toggle, or the drawer's own close button. */
async function setInspector(page, open, activation = 'click') {
  const current = await page.getAttribute('#inspector-toggle', 'aria-expanded') === 'true';
  if (current !== open) {
    const target = !open && await exists(page, '#inspector-close') ? '#inspector-close' : '#inspector-toggle';
    if (activation === 'click') await page.click(target);
    else {
      await page.focus(target);
      await page.keyboard.press(activation);
    }
  }
  await expectInspector(page, open);
}

/** A tab=details entry at 720px and wider: Timeline in the center, the inspector on Info. */
async function expectWideDetails(page, row) {
  await expectSelection(page, row, 'timeline');
  await expectInspector(page, true, `selected card ${row.id} with the inspector open on Info`);
  await until('inspector run details', () => exists(page, '#inspector-panel-info .inspector-run .details-nav'));
}

/** The keyboard focus is visible: the hit test at its centre reaches it, not a cover. */
async function focusNotObscured(page, where) {
  const result = await page.evaluate(() => {
    const el = document.activeElement;
    if (!el || el === document.body) return 'body';
    const r = el.getBoundingClientRect();
    const left = Math.max(r.left, 0);
    const right = Math.min(r.right, innerWidth);
    const top = Math.max(r.top, 0);
    const bottom = Math.min(r.bottom, innerHeight);
    if (right <= left || bottom <= top) return `#${el.id || el.tagName} is outside the viewport`;
    const hit = document.elementFromPoint((left + right) / 2, (top + bottom) / 2);
    return hit && (hit === el || el.contains(hit)) ? '' : `#${el.id || el.className} is covered by ${hit?.id || hit?.className || hit?.tagName}`;
  });
  check(result === '' || result === 'body', `${where}: focus obscured: ${result}`);
}

/** Phone widths use the ⓘ disclosure; wider ones the inspector. */
async function information(page, open, activation = 'click') {
  if (await exists(page, '#detail-information-toggle')) await disclosure(page, open, activation);
  else await setInspector(page, open, activation);
}

async function timelineAnchor(page) {
  return page.evaluate(() => {
    const el = document.getElementById('timeline');
    const box = el.getBoundingClientRect();
    const item = [...el.querySelectorAll('[data-key]')].find((n) => n.getBoundingClientRect().bottom > box.top);
    return { key: item.dataset.key, offset: item.getBoundingClientRect().top - box.top };
  });
}

async function sameAnchor(page, anchor, where) {
  await until(`${where}: timeline anchor restored`, () => page.evaluate(({ key, offset }) => {
    const el = document.getElementById('timeline');
    const item = [...el.querySelectorAll('[data-key]')].find((n) => n.dataset.key === key);
    return item && Math.abs(item.getBoundingClientRect().top - el.getBoundingClientRect().top - offset) <= 2;
  }, anchor));
}

/** Resolve text/background through transparent layers and ancestor opacity. */
async function detailContrast(page, where, rootSelector = '.detail-page') {
  const bad = await page.evaluate((rootSelector) => {
    const rgba = (s) => {
      const n = s.match(/[\d.]+/g).map(Number);
      return [n[0], n[1], n[2], n[3] ?? 1];
    };
    const over = (a, b) => {
      const alpha = a[3] + b[3] * (1 - a[3]);
      return alpha ? [0, 1, 2].map((i) => (a[i] * a[3] + b[i] * b[3] * (1 - a[3])) / alpha).concat(alpha) : [0, 0, 0, 0];
    };
    const paint = (el, ink) => {
      for (let n = el; n; n = n.parentElement) {
        const cs = getComputedStyle(n);
        ink = over(ink, rgba(cs.backgroundColor));
        ink[3] *= Number(cs.opacity);
      }
      return over(ink, [255, 255, 255, 1]);
    };
    const luminance = (rgb) => rgb.slice(0, 3).map((v) => v / 255).map((v) => v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4)
      .reduce((sum, v, i) => sum + v * [0.2126, 0.7152, 0.0722][i], 0);
    const contrast = (a, b) => (Math.max(luminance(a), luminance(b)) + 0.05) / (Math.min(luminance(a), luminance(b)) + 0.05);
    const failures = [];
    const root = document.querySelector(rootSelector);
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    for (let t = walker.nextNode(); t; t = walker.nextNode()) {
      const el = t.parentElement;
      if (!t.textContent.trim() || el.closest('.visually-hidden, .term-host, :disabled, [aria-disabled="true"]') || !el.checkVisibility()) continue;
      const cs = getComputedStyle(el);
      const ratio = contrast(paint(el, rgba(cs.color)), paint(el, [0, 0, 0, 0]));
      if (ratio < 4.5) failures.push(`${el.id || el.className || el.tagName} text ${ratio.toFixed(2)} (${cs.color})`);
    }
    const input = document.getElementById('composer-input');
    if (input && !input.disabled) {
      const cs = getComputedStyle(input);
      if (contrast(paint(input, rgba(cs.color)), paint(input, [0, 0, 0, 0])) < 4.5) failures.push('composer input text');
    }
    const focused = document.activeElement;
    if (root.contains(focused) && focused.matches(':focus-visible')) {
      const cs = getComputedStyle(focused);
      const ratio = contrast(rgba(cs.outlineColor), paint(focused.parentElement, [0, 0, 0, 0]));
      if (parseFloat(cs.outlineWidth) < 3 || ratio < 3) failures.push(`focus outline ${ratio.toFixed(2)}`);
    }
    return failures;
  }, rootSelector);
  check(!bad.length, `${where}: contrast failures: ${bad.join(', ')}`);
}

/** The phone ⓘ disclosure: collapsed by default, keyboard reachable and bounded. */
async function compactDisclosure(page, fx, width, height, scheme, variant) {
  check(await page.evaluate(() => document.getElementById('detail-information').hidden), 'fresh view was not collapsed');
  await page.focus('#detail-information-toggle');
  await page.keyboard.press('Tab');
  check(await activeId(page) === 'overflow-button', 'collapsed information entered the tab order');
  await disclosure(page, true, 'Enter');
  check(await page.evaluate(() => document.activeElement.matches(':focus-visible') && parseFloat(getComputedStyle(document.activeElement).outlineWidth) >= 3), 'keyboard disclosure focus is invisible');
  const info = await page.evaluate(() => {
    const el = document.getElementById('detail-information');
    return { height: el.clientHeight, text: el.textContent, labelled: el.getAttribute('aria-label'), tab: el.tabIndex };
  });
  // The command palette's details: live activity as the task, then the header's fields.
  const fields = headerFields(fx, 'run-7');
  for (const k of ['project', 'branch', 'location', 'started']) check(info.text.includes(fields[k]), `expanded information lost ${k}`);
  for (const part of ['Taskediting', `Session${fields.session_id}`, 'codex', 'needs input', '[7]', 'Weekly · 9%']) check(info.text.includes(part), `expanded information lost ${part}`);
  check(info.labelled === 'Agent information' && info.tab === 0 && info.height <= Math.min(height * 0.3, 240), 'information region not labelled, keyboard scrollable or bounded');
  await page.focus('#detail-information');
  await page.keyboard.press('End');
  await until('information scrolled to its end', () => page.evaluate(() => {
    const el = document.getElementById('detail-information');
    return el.scrollTop + el.clientHeight >= el.scrollHeight - 2;
  }));
  await page.focus('#detail-information-toggle');
  await page.keyboard.press('Tab');
  await page.keyboard.press('Shift+Tab');
  // Focus the persistent disclosure before a confirmed header refresh.
  await page.focus('#detail-information-toggle');
  await fixturePoll(page, fx);
  check(await activeId(page) === 'detail-information-toggle', 'poll replaced the disclosure/focus');
  for (const tab of ['details', 'term', 'timeline']) {
    await page.click(`#tab-${tab}`);
    await until(`${tab} ready`, () => exists(page, tab === 'term' ? '.xterm-rows' : `#panel-${tab}`));
    check(await page.getAttribute('#detail-information-toggle', 'aria-expanded') === 'true', 'tab change reset disclosure');
  }
  await page.focus('#detail-information-toggle');
  await detailContrast(page, `${width} ${scheme} expanded ${variant}`);
  await disclosure(page, false, 'Space');
}

/** The 1024px inspector drawer: closed by default, keyboard opened, scrollable, dismissed. */
async function compactInspector(page, fx, width, scheme, variant) {
  await expectInspector(page, false, 'fresh split view has a closed inspector');
  await page.focus('#inspector-toggle');
  await page.keyboard.press('Tab');
  check(await activeId(page) === 'toolbar-focus', 'the closed inspector entered the tab order');
  await setInspector(page, true, 'Enter');
  check(await activeId(page) === 'inspector-tab-info', 'keyboard opening did not focus the Info tab');
  check(await page.evaluate(() => document.activeElement.matches(':focus-visible') && parseFloat(getComputedStyle(document.activeElement).outlineWidth) >= 3), 'keyboard inspector focus is invisible');
  await until('healthy quota in the inspector', () => exists(page, '#detail-inspector #usage .usage-value'));
  const text = await textOf(page, '#detail-inspector');
  const fields = headerFields(fx, 'run-7');
  for (const k of ['project', 'branch', 'location', 'started']) check(text.includes(fields[k]), `inspector information lost ${k}`);
  for (const part of ['Taskediting', `Session${fields.session_id}`, 'codex', 'needs input', '[7]', 'Weekly · 9%', 'Run details', 'Latest']) check(text.includes(part), `inspector information lost ${part}`);
  await page.focus('#inspector-panel-info');
  await page.keyboard.press('End');
  await until('inspector scrolled to its end', () => page.evaluate(() => {
    const el = document.getElementById('inspector-panel-info');
    return el.scrollTop + el.clientHeight >= el.scrollHeight - 2;
  }));
  await page.focus('#inspector-tab-info');
  await fixturePoll(page, fx);
  check(await activeId(page) === 'inspector-tab-info', 'poll replaced the inspector/focus');
  await detailContrast(page, `${width} ${scheme} inspector ${variant}`, '#detail-inspector');
  await noHorizontalOverflow(page, `inspector ${width} ${scheme} ${variant}`);
  await noClippedControls(page, `inspector ${width} ${scheme} ${variant}`);
  await touchTargets(page, `inspector ${width} ${scheme} ${variant}`, '#detail-inspector');
  await page.keyboard.press('Escape');
  await expectInspector(page, false, 'Escape closed the drawer');
  check(await activeId(page) === 'inspector-toggle', 'Escape did not return focus to the inspector toggle');
  for (const tab of ['term', 'timeline']) {
    await page.click(`#tab-${tab}`);
    await until(`${tab} ready`, () => exists(page, tab === 'term' ? '.xterm-rows' : `#panel-${tab}`));
  }
}

async function compactDetail(open, width, scheme) {
  const height = width === 320 ? 640 : width === 390 ? 844 : 768;
  const { page, fx } = await open({ viewport: { width, height }, colorScheme: scheme });
  // Phones keep the ⓘ disclosure and the Details tab; 1024 px uses the inspector drawer.
  const phone = width < 720;
  await openDetail(page);
  await page.emulateMedia({ colorScheme: scheme });
  for (const variant of ['short', 'long']) {
    fx.header = variant;
    await fixturePoll(page, fx);
    if (phone) await until('healthy quota and composer', () => exists(page, '#usage .usage-value'));
    else await until('composer', () => exists(page, '#composer-input'));
    const g = await detailGeometry(page);
    check(g.width === width && g.height === height && g.dark === (scheme === 'dark'), 'wrong detail viewport/theme');
    check(g.safeTop === 0 && g.safeBottom === 0, 'budget fixture requires zero emulated safe-area insets');
    // At 1024 px the action toolbar adds one row of 44 px controls to the header.
    const bar = width === 1024 ? await page.evaluate(() => document.querySelector('.action-bar')?.getBoundingClientRect().height ?? 0) : 0;
    if (width === 1024) check(bar > 0 && bar <= 44 + 6, `action toolbar is not a single row at 1024px: ${bar}`);
    check(g.header <= 96 + bar && g.composer <= 64, `detail chrome too tall: ${JSON.stringify({ ...g, bar })}`);
    if (width !== 1024) check(g.timeline >= (width === 320 ? 450 : 650), `timeline budget failed: ${JSON.stringify(g)}`);
    fs.mkdirSync(RESULTS_DIR, { recursive: true });
    fs.writeFileSync(path.join(RESULTS_DIR, `final-${width}-${scheme}-${variant}.json`), JSON.stringify(g, null, 2));
    const baselineFile = path.join(RESULTS_DIR, `baseline-${width}-${scheme}-${variant}.json`);
    console.log(`GEOMETRY ${variant} ${scheme}: final ${JSON.stringify(g)}; baseline ${fs.existsSync(baselineFile) ? fs.readFileSync(baselineFile, 'utf8').replace(/\s+/g, ' ') : 'not recorded in this checkout'}`);
    if (phone) await compactDisclosure(page, fx, width, height, scheme, variant);
    else await compactInspector(page, fx, width, scheme, variant);
    await until('timeline remains pinned after collapse', async () => (await scrollState(page)).atBottom);
    await noHorizontalOverflow(page, `detail ${width} ${scheme} ${variant}`);
    await noClippedControls(page, `detail ${width} ${scheme} ${variant}`);
    await touchTargets(page, `detail ${width} ${scheme} ${variant}`);
    check(await page.evaluate(() => getComputedStyle(document.getElementById('composer-input')).fontSize === '16px'), 'composer input font changed');
    if (width === 1024) check(await page.evaluate(() => getComputedStyle(document.querySelector('.event')).maxWidth === '80%'), 'desktop message width changed');
    fs.mkdirSync(RESULTS_DIR, { recursive: true });
    await page.screenshot({ path: path.join(RESULTS_DIR, `compact-detail-${width}-${scheme}-${variant}.png`), mask: [page.locator('#composer-input')] });
    await detailContrast(page, `${width} ${scheme} collapsed ${variant}`);
  }
  await noInjection(page);
  // Reflow keeps a reader's item/offset rather than interpreting geometry as arrivals.
  await page.evaluate(() => { const el = document.getElementById('timeline'); el.scrollTop = 500; });
  await nextFrame(page);
  let anchor = await timelineAnchor(page);
  // The 1024 px drawer overlays the detail: the reading position must not move either.
  await information(page, true);
  await sameAnchor(page, anchor, 'expand');
  await information(page, false);
  await sameAnchor(page, anchor, 'collapse');
  check(!(await exists(page, '#timeline-new')), 'geometry alone announced new messages');
  await page.setViewportSize({ width: width - 20, height });
  await nextFrame(page);
  await sameAnchor(page, anchor, 'width reflow');
  await page.setViewportSize({ width, height });
  await nextFrame(page);
  await sameAnchor(page, anchor, 'width restored');
  await page.fill('#composer-input', 'draft line one\nline two\nline three\nline four');
  await nextFrame(page);
  await sameAnchor(page, anchor, 'multiline draft');
  await page.evaluate(() => document.getElementById('composer-input').setSelectionRange(3, 9));
  await information(page, true);
  check(await page.evaluate(() => { const el = document.getElementById('composer-input'); return el.selectionStart === 3 && el.selectionEnd === 9; }), 'disclosure changed draft selection');
  fx.code = true;
  fx.latest += 1;
  // Trigger data delivery and geometry in the same browser task; neither can
  // overwrite the pre-change reading anchor.
  await page.evaluate((id) => { document.dispatchEvent(new Event('visibilitychange')); document.getElementById(id).click(); },
    phone ? 'detail-information-toggle' : 'inspector-toggle');
  await until('simultaneous appended event', () => exists(page, `#timeline [data-key="e${fx.latest}"] code`));
  await nextFrame(page);
  await sameAnchor(page, anchor, 'simultaneous append/collapse');
  await information(page, true);
  await sameAnchor(page, anchor, 'append while disclosed');
  // Pointer use of the timeline closes the drawer, so the remaining steps run without it.
  if (!phone) await information(page, false);
  check((await textOf(page, '#timeline code')).includes('long_code_token'.repeat(30)), 'event code was clipped or lost');
  await detailContrast(page, 'event code');
  await page.locator('#timeline-earlier').scrollIntoViewIfNeeded();
  await nextFrame(page);
  anchor = await timelineAnchor(page);
  await page.click('#timeline-earlier');
  await until('earlier messages', () => exists(page, '[data-key="e1"]'));
  await sameAnchor(page, anchor, 'prepend while disclosed');
  await page.locator('.event-read').scrollIntoViewIfNeeded();
  await nextFrame(page);
  anchor = await timelineAnchor(page);
  // Phones read in a sheet; the 1024 px drawer reads in its Reader tab, over
  // the conversation, without moving it.
  await page.click('.event-read');
  if (phone) await sheetReady(page, 'sheet-reader', 'expanded reader focus');
  else await inspectorReaderReady(page, 'complete message text', 'expanded Reader focus');
  await detailContrast(page, 'message reader', phone ? '.detail-page' : '#detail-inspector');
  await page.keyboard.press('Escape');
  await sameAnchor(page, anchor, 'reader close');
  await page.locator('.tools-group').scrollIntoViewIfNeeded();
  await nextFrame(page);
  anchor = await timelineAnchor(page);
  await page.click('.tools-group');
  await textUntil(page, phone ? '#sheet-reader' : '#inspector-panel-reader', 'cargo test', 'tool reader content');
  await detailContrast(page, 'code reader', phone ? '.detail-page' : '#detail-inspector');
  // The drawer reopens on Info for the remaining checks.
  if (!phone) await page.click('#inspector-tab-info');
  await page.keyboard.press('Escape');
  await sameAnchor(page, anchor, 'tools close');
  if (width !== 1024) {
    await page.setViewportSize({ width, height: 480 });
    await nextFrame(page);
    await sameAnchor(page, anchor, 'reduced height');
    check((await detailGeometry(page)).timeline > 0, 'reduced-height timeline disappeared');
    for (const sel of ['#composer-input', '#composer-send', '#composer-prompts']) {
      await page.locator(sel).scrollIntoViewIfNeeded();
      check(await page.locator(sel).evaluate((el) => { const r = el.getBoundingClientRect(); return r.top >= 0 && r.bottom <= innerHeight; }), `${sel} unreachable at reduced height`);
    }
    await noClippedControls(page, 'reduced height');
    await page.setViewportSize({ width, height });
    await nextFrame(page);
    await sameAnchor(page, anchor, 'restore height');
  }
  check(await valueOf(page, '#composer-input') === 'draft line one\nline two\nline three\nline four', 'resize/disclosure changed draft');
  check(fx.count('/api/agent/prompt') === 0, 'layout changes submitted a prompt');
  await page.click('#tab-term');
  await terminalFits(page);
  await information(page, !phone);
  await terminalFits(page);
}

async function terminalViewport(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 640 } });
  fx.termRows = 160;
  await openApp(page, detailHash('run-7', 'term'));
  const scroll = page.locator('.screen-scroll');
  const promptVisible = async (what) => {
    await terminalFits(page);
    await until(what, () => scroll.evaluate((el) => {
      const row = el.querySelector('.xterm-rows > :last-child');
      const rect = row.getBoundingClientRect();
      const viewport = el.getBoundingClientRect();
      return row.textContent.includes('2. No') && rect.height > 0 &&
        rect.top >= Math.max(0, viewport.top) - 1 && rect.bottom <= Math.min(innerHeight, viewport.bottom) + 1 &&
        el.scrollTop > 20 && el.scrollHeight - el.clientHeight - el.scrollTop <= 2;
    }));
  };
  await promptVisible('final row visible on attach');
  await page.setViewportSize({ width: 640, height: 390 });
  await promptVisible('final row visible after rotation');
  await page.setViewportSize({ width: 640, height: 360 });
  await promptVisible('final row visible after height-only resize');

  await scroll.evaluate((el) => { el.scrollTop = 120; });
  await nextFrame(page);
  const readingRow = () => scroll.evaluate((el) => {
    const row = el.querySelector('.xterm-rows > :first-child').getBoundingClientRect();
    return (el.getBoundingClientRect().top - row.top) / row.height;
  });
  const previous = await readingRow();
  await page.setViewportSize({ width: 390, height: 600 });
  await terminalFits(page);
  await until('same row at the top after resizing while reading', async () =>
    Math.abs(await readingRow() - previous) < 0.5);
  await scroll.evaluate((el) => { el.scrollTop = el.scrollHeight; });
  // The terminal records that the reader is pinned from the scroll event. After
  // the viewport changes it ignores a late scroll that sits at the new maximum,
  // which a reflow clamp also produces. Let it arrive before the resize below,
  // as a user's scroll would.
  await nextFrame(page);
  await promptVisible('reader returned to the final row');
  await page.setViewportSize({ width: 390, height: 510 });
  await promptVisible('final row follows a subsequent resize');

  // A scroll to the end in the same frame as a resize still pins: its scroll
  // event arrives after the reflow, ahead of the resize observer. One task
  // scrolls and shrinks the output, which forces that order.
  await scroll.evaluate((el) => { el.scrollTop = 120; });
  await nextFrame(page);
  await scroll.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(`.screen-scroll { flex: none; min-height: 0; height: ${el.offsetHeight - 90}px; }`);
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    window.__yinzShrunkOutput = sheet;
  });
  await promptVisible('final row stays pinned when the reader returns during a resize');
  await page.evaluate(() => {
    document.adoptedStyleSheets = document.adoptedStyleSheets.filter((sheet) => sheet !== window.__yinzShrunkOutput);
  });
  await promptVisible('final row follows the restored output height');

  // A short viewport has to fit output, quick keys, and a multiline draft
  // even when the information panel and the on-screen keyboard share it.
  await page.setViewportSize({ width: 390, height: 480 });
  await disclosure(page, true);
  await page.fill('#composer-input', 'First line\nSecond line\nThird line\nFourth line');
  await promptVisible('last terminal row above the composer with a multiline draft');
  const geometry = await page.evaluate(() => {
    const bounds = (selector) => document.querySelector(selector).getBoundingClientRect();
    const screen = bounds('.screen-scroll');
    const keys = bounds('.screen-keys');
    const button = bounds('.screen-keys .quick-key');
    const composer = bounds('.composer-dock');
    return { outputBottom: screen.bottom, keysTop: keys.top, buttonBottom: button.bottom,
      keysBottom: keys.bottom, composerTop: composer.top, composerBottom: composer.bottom, height: innerHeight };
  });
  check(geometry.outputBottom <= geometry.keysTop + 1 && geometry.buttonBottom <= geometry.keysBottom + 1 &&
    geometry.keysBottom <= geometry.composerTop + 1 && geometry.composerBottom <= geometry.height + 1,
    `terminal controls overlap or extend below the viewport: ${JSON.stringify(geometry)}`);
}

async function terminalStream(open) {
  const { page, fx } = await open();
  fx.termStream = true;
  await openApp(page, detailHash('run-7', 'screen'));
  await textUntil(page, '.xterm-rows', '2. No', 'stream opens a populated terminal');
  const quickKey = page.locator('.screen-keys .quick-key').first();
  await until('stream releases input after its settling read', () => quickKey.isEnabled());
  const [first] = fx.sockets;
  check(JSON.stringify(first.hello.agent) === JSON.stringify(REF7) && !('after' in first.hello), 'wrong stream target or cursor');
  const stream = (socket) => Buffer.concat(socket.inputs.filter((data) => typeof data === 'string').map((data) => Buffer.from(data, 'base64'))).toString();
  await page.locator('.xterm-screen').click();
  await page.keyboard.type('abc');
  await page.keyboard.press('Control+c');
  await until('typing streams in order', () => stream(first) === 'abc'
    && JSON.stringify(first.inputs.at(-1)) === JSON.stringify({ bare_key: { Char: 'c' }, key_modifiers: ['Ctrl'] }));
  await page.click('.screen-keys [data-key="enter"]');
  await until('quick keys keep their route', () => fx.count('/api/agent/keys') === 1);
  first.ws.send(JSON.stringify({ type: 'frame', terminal: { cols: 120, rows: 24, snapshot: false, cursor: '1-41',
    data: Buffer.from('\r\nStreamed line').toString('base64') } }));
  await textUntil(page, '.xterm-rows', 'Streamed line', 'pushed output rendered');

  // The connection's lifetime ends: resume from the cursor without a reset.
  await first.ws.close({ code: 1001, reason: 'connection lifetime' });
  await until('stream resumed', () => fx.sockets.length === 2);
  check(fx.sockets[1].hello.after === '1-41', 'resumed stream lost its cursor');
  await textUntil(page, '.xterm-rows', 'Legacy mode', 'resumed delta rendered');
  check((await textOf(page, '.xterm-rows')).includes('Streamed line'), 'resume reset the terminal');
  await until('input resumes', () => quickKey.isEnabled());

  // A failed write stops input until Reconnect; output resumes on its own.
  fx.sockets[1].ws.send(JSON.stringify({ type: 'error', source: 'input', outcome: 'rejected', message: 'pane gone quiet' }));
  await fx.sockets[1].ws.close({ code: 4500, reason: 'terminal unavailable' });
  await textUntil(page, '.screen-feedback', 'Input stopped', 'failed write reported');
  await until('stream retried after the failure', () => fx.sockets.length === 3);
  check(await quickKey.isDisabled(), 'retried stream released input after a failed write');
  await page.getByRole('button', { name: 'Reconnect' }).click();
  await until('reconnected stream', () => fx.sockets.length === 4);
  await until('input after Reconnect', () => quickKey.isEnabled());
  await page.locator('.xterm-helper-textarea').focus();
  await page.keyboard.type('z');
  await until('fresh input on the new stream', () => stream(fx.sockets[3]) === 'z');
  check(fx.count('/api/agent/term') === 0 && fx.count('/api/agent/term/input') === 0, 'the stream fell back to polling');

  // A plugin that keeps its own input route admits output only. Output still streams,
  // and typing goes through that route, which decides each write.
  fx.termStreamInput = false;
  await page.getByRole('button', { name: 'Refresh' }).click();
  await until('output-only stream', () => fx.sockets.length === 5);
  await until('input after an output-only stream opens', () => quickKey.isEnabled());
  await page.locator('.xterm-helper-textarea').focus();
  await page.keyboard.type('q');
  await until('typing takes the input route', () => fx.bodies('/api/agent/term/input')
    .some((body) => body.data === Buffer.from('q').toString('base64')));
  check(fx.sockets[4].inputs.length === 0 && fx.count('/api/agent/term') === 0, 'an output-only stream sent input or polled');

  // Refresh while a frame is still being written. Its cursor is recorded when it lands,
  // so the next stream opens after it. Resuming from the cursor before it would write
  // the frame twice. xterm parses a write in a later task, so a click made two
  // microtasks after the frame's message, past the app's own listener, lands inside it.
  await page.evaluate(() => {
    const add = EventTarget.prototype.addEventListener;
    let clicked = false;
    EventTarget.prototype.addEventListener = function addWithRefresh(type, listener, options) {
      add.call(this, type, listener, options);
      if (type !== 'message' || !(this instanceof WebSocket)) return;
      add.call(this, 'message', (event) => {
        if (clicked || typeof event.data !== 'string' || !event.data.includes('"1-90"')) return;
        clicked = true;
        Promise.resolve().then(() => queueMicrotask(() => document.querySelector('.screen-status .link-button').click()));
      });
    };
  });
  await page.getByRole('button', { name: 'Refresh' }).click();
  await until('stream to refresh during a write', () => fx.sockets.length === 6);
  // xterm parses the first write after typing at once. Spend that on another frame.
  fx.sockets[5].ws.send(JSON.stringify({ type: 'frame', terminal: { cols: 120, rows: 24, snapshot: false, cursor: '1-89',
    data: Buffer.from('\r\nSettled line').toString('base64') } }));
  await textUntil(page, '.xterm-rows', 'Settled line', 'output before the interrupted write');
  fx.sockets[5].ws.send(JSON.stringify({ type: 'frame', terminal: { cols: 120, rows: 24, snapshot: false, cursor: '1-90',
    data: Buffer.from('\r\nInterrupted line').toString('base64') } }));
  await until('stream reopened during a write', () => fx.sockets.length === 7);
  check(fx.sockets[6].hello.after === '1-90', 'a stream opened during a write resumed from the cursor before its frame');
}

async function terminalInteraction(open, width, scheme) {
  const { page, fx } = await open({ viewport: { width, height: 640 }, colorScheme: scheme });
  await openApp(page, detailHash('run-7', 'screen'));
  await textUntil(page, '.xterm-rows', '2. No', 'legacy route opens a populated terminal');
  check(fx.sockets.length === 1 && fx.count('/api/agent/term') > 0, 'a refused stream did not fall back to polling');
  await until('screen reader can read ? Allow edit', () =>
    page.getByRole('listitem').filter({ hasText: '? Allow edit' }).isVisible());
  await terminalFits(page);
  await page.setViewportSize({ width: 640, height: width });
  await terminalFits(page);
  await noHorizontalOverflow(page, 'rotated terminal');
  await page.locator('.xterm-screen').click();
  await page.keyboard.type('abc');
  await page.keyboard.press('ArrowUp');
  await page.keyboard.press('Control+c');
  const textarea = page.locator('.xterm-helper-textarea');
  await textarea.evaluate((el) => {
    // Mobile dictation can insert text without a preceding key event.
    el.setRangeText('voix 🎙');
    el.dispatchEvent(new InputEvent('input', { inputType: 'insertText', data: 'voix 🎙', composed: true }));
    el.dispatchEvent(new CompositionEvent('compositionstart'));
    el.value += '字';
    el.dispatchEvent(new CompositionEvent('compositionend', { data: '字' }));
    el.dispatchEvent(new InputEvent('input', { inputType: 'insertText', data: '字', composed: true }));
  });
  const pasteText = (text) => textarea.evaluate((el, data) => {
    const paste = new ClipboardEvent('paste', { bubbles: true });
    paste.clipboardData.setData('text/plain', data);
    el.dispatchEvent(paste);
  }, text);
  const inputPath = '/api/agent/term/input';
  const keyboardBytes = (body) => typeof body.data === 'string';
  const received = () => Buffer.concat(fx.bodies(inputPath).filter(keyboardBytes).map((body) => Buffer.from(body.data, 'base64')));
  const typed = 'abc\x1bOAvoix 🎙字';
  await until('input-only text and IME commit arrive once', () => received().toString() === typed);
  const typedBodies = fx.bodies(inputPath);
  const control = typedBodies.findIndex((body) => !keyboardBytes(body));
  check(JSON.stringify(typedBodies[control]?.data) === JSON.stringify({ bare_key: { Char: 'c' }, key_modifiers: ['Ctrl'] })
    && typedBodies.filter((body) => !keyboardBytes(body)).length === 1
    && Buffer.concat(typedBodies.slice(0, control).map((body) => Buffer.from(body.data, 'base64'))).toString() === 'abc\x1bOA',
    'Ctrl+C lost its physical identity or arrived out of order');
  await pasteText('貼り付け');
  const expected = typed + '\x1b[200~貼り付け\x1b[201~';
  try {
    await until('ordered keyboard and bracketed paste bytes', () => received().toString() === expected);
  } catch (error) {
    throw new Error(`${error.message}; fixture received ${received().toString('hex')}, focused ${await page.evaluate(() => document.activeElement.className)}`);
  }
  const readPath = '/api/agent/term';
  const quickKey = page.locator('.screen-keys .quick-key').first();
  const inputText = (body) => keyboardBytes(body) ? Buffer.from(body.data, 'base64').toString() : null;
  // Twelve framing bytes plus the UTF-8 payload fill one guarded write.
  const atLimit = 'p'.repeat(16370) + 'é';
  const framed = '\x1b[200~' + atLimit + '\x1b[201~';
  await pasteText(atLimit + 'x');
  await textUntil(page, '.screen-feedback', '16 KiB', 'oversized paste rejected locally');
  check(await quickKey.isEnabled(), 'size warning disabled the terminal');
  const beforePaste = fx.count(inputPath);
  fx.fail.set(inputPath, { mode: 'hold', times: 1 });
  await pasteText(atLimit);
  await until('complete paste in flight', () => fx.held.length === 1);
  check(inputText(fx.bodies(inputPath)[beforePaste]) === framed, 'paste boundaries or size changed');
  // Hold queued typing across a failed read and multipart replacement.
  await page.keyboard.type('q');
  fx.fail.set(readPath, { mode: 'abort', times: Infinity });
  await until('failed read pauses typing', () => quickKey.isDisabled());
  await fx.held.shift().fulfill({ status: 200, json: { response: { outcome: 'ok' } } });
  await page.keyboard.type('ignored');
  fx.fail.set(readPath, { mode: 'hold', times: 3 });
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  const part = async (frame) => {
    await until('held replay read', () => fx.held.length === 1);
    return fx.held.shift().fulfill({ status: 200, json: { response: { outcome: 'ok',
      terminal: { cols: 120, rows: 24, ...frame },
    } } });
  };
  await part({ snapshot: true, snapshot_continues: true, cursor: 'part:1', data: Buffer.from('\x1b[?2004h').toString('base64') });
  await part({ snapshot: false, cursor: 'capture' });
  await until('live read outstanding', () => fx.held.length === 1);
  check(await quickKey.isDisabled(), 'queued typing released at capture offset');
  check(fx.count(inputPath) === beforePaste + 1, 'queued typing reached stale dialog');
  await part({ snapshot: false, cursor: '1-40', data: Buffer.from('Current dialog').toString('base64') });
  await until('live poll releases queued typing once', () => received().toString() === expected + framed + 'q');
  await page.setViewportSize({ width, height: 640 });
  await terminalFits(page, 'Current dialog');
  fx.termMouse = true;
  await textUntil(page, '.xterm-rows', 'Mouse mode', 'alternate-screen mouse application');
  await until('screen reader can read Mouse mode', () =>
    page.getByRole('listitem').filter({ hasText: 'Mouse mode' }).isVisible());
  const grid = page.locator('.xterm-screen');
  await grid.scrollIntoViewIfNeeded();
  const box = await grid.boundingBox();
  // Readable text can be wider than the panel, which scrolls sideways to its columns.
  const point = (column) => page.locator('.screen-scroll').evaluate((el, column) => {
    const grid = el.querySelector('.xterm-screen');
    const x = () => { const rect = grid.getBoundingClientRect(); return rect.left + rect.width * (column - 0.5) / 120; };
    el.scrollLeft += x() - el.getBoundingClientRect().left - el.clientWidth / 2;
    return x();
  }, column);
  const y = box.y + box.height * 2.5 / 24;
  const beforeMouse = fx.count(inputPath);
  await page.mouse.move(await point(99), y);
  await page.mouse.down();
  await page.mouse.move(await point(100), y);
  await page.mouse.up();
  const mouseBytes = (start) => Buffer.concat(fx.bodies(inputPath).slice(start).map(({ data }) => Buffer.from(data.mouse, 'base64')));
  await until('SGR press, drag and release at scaled coordinates', () =>
    mouseBytes(beforeMouse).toString() === '\x1b[<0;99;3M\x1b[<32;100;3M\x1b[<0;100;3m');
  fx.fail.set(inputPath, { mode: 'abort', times: 1, matches: (entry) => inputText(entry.body) === framed });
  await pasteText(atLimit);
  await textUntil(page, '.screen-feedback', 'Input stopped', 'uncertain terminal input stops delivery');
  const reads = fx.count(readPath);
  await until('polling continues after the failed write', () => fx.count(readPath) >= reads + 2);
  check(await quickKey.isDisabled(), 'successful poll enabled input after a failed write');
  const writes = fx.count(inputPath);
  await page.keyboard.type('discarded');
  await page.getByRole('button', { name: 'Reconnect' }).click();
  await until('reconnected to the same pane', () => page.locator('.screen-keys .quick-key').first().isEnabled());
  await page.locator('.xterm-helper-textarea').focus();
  await page.keyboard.type('z');
  await until('fresh input after reconnect', () => fx.count('/api/agent/term/input') === writes + 1);
  check(received().toString().endsWith(framed + 'z'), `unexpected bytes after reconnect: ${received().subarray(-32).toString('hex')}`);

  const beforeKeys = fx.count(inputPath);
  await page.keyboard.type('a');
  await page.keyboard.press('Shift+Enter');
  await page.keyboard.press('Control+Tab');
  await page.keyboard.press('Enter');
  await page.keyboard.type('b');
  const ordered = [
    'YQ==', { bare_key: 'Enter', key_modifiers: ['Shift'] },
    { bare_key: 'Tab', key_modifiers: ['Ctrl'] }, 'DQ==', 'Yg==',
  ];
  await until('Kitty modified keys preserve identity and queue order', () => {
    const delivered = fx.bodies(inputPath).slice(beforeKeys).map((body) => body.data);
    return JSON.stringify(delivered) === JSON.stringify(ordered);
  });

  fx.termMouse = 'legacy';
  await textUntil(page, '.xterm-rows', 'Legacy mouse', 'legacy encoding with unbracketed paste');
  fx.fail.set(inputPath, { mode: 'hold', times: 1 });
  await page.keyboard.type('h');
  await until('keyboard write in flight before mouse and paste', () => fx.held.length === 1);
  const beforeMixed = fx.count(inputPath);
  await page.mouse.click(await point(1), y);
  const legacyPress = '\x1b[M !#';
  const legacyClick = legacyPress + '\x1b[M#!#';
  await pasteText(legacyPress);
  await page.mouse.click(await point(100), y); // column 100 encodes as a single non-UTF-8 byte
  await page.keyboard.press('Enter');
  await page.keyboard.type('k');
  await fx.held.shift().fulfill({ status: 200, json: { response: { outcome: 'ok' } } });
  const encode = (s) => Buffer.from(s, 'latin1').toString('base64');
  const mixed = [{ mouse: encode(legacyClick) }, encode(legacyPress),
    { mouse: encode('\x1b[M \x84#\x1b[M#\x84#') }, 'DQ==', 'aw=='];
  await until('legacy mouse, identical keyboard paste, mouse, Enter and typing retain order', () =>
    JSON.stringify(fx.bodies(inputPath).slice(beforeMixed).map((body) => body.data)) === JSON.stringify(mixed));

  fx.termMouse = false;
  await textUntil(page, '.xterm-rows', 'Legacy mode', 'pane disabled Kitty keyboard mode');
  const beforeShiftEnter = fx.count(inputPath);
  await page.keyboard.press('Shift+Enter');
  await until('Shift+Enter has the same physical identity after a legacy frame', () =>
    JSON.stringify(fx.bodies(inputPath)[beforeShiftEnter]?.data) === JSON.stringify(ordered[1]));

  // The fixture records Shift+Enter before checking its bearer. Only the byte
  // request, which follows the key reply, should consume this hold.
  fx.fail.set(inputPath, { mode: 'hold', times: 1, matches: (entry) => keyboardBytes(entry.body) });
  await pasteText(atLimit);
  const heldPaste = await until('paste request before navigation', () => fx.held[0]);
  check(inputText(heldPaste.request().postDataJSON()) === framed, 'navigation can discard a paste suffix');
  await page.click('#tab-details');
  await fx.held.shift().abort();
}

async function detailSafety(open, width, scheme) {
  const { page, fx } = await open({ viewport: { width, height: 480 }, colorScheme: scheme });
  fx.header = 'long';
  await openDetail(page);
  await page.emulateMedia({ colorScheme: scheme });
  await disclosure(page, true);
  await page.fill('#composer-input', 'Saved draft\nsecond line\nthird line\nfourth line');
  fx.fail.set('/api/agent/prompt', { mode: 'abort', times: 1 });
  await page.click('#composer-send');
  await textUntil(page, '#submission-unknown', 'Outcome unknown', 'saved submission feedback');
  // An in-flight poll can consume a one-shot failure before fixturePoll refreshes.
  // Keep the outage active through inspection, then explicitly recover below.
  fx.fail.set('/api/history', { mode: 'abort', times: Infinity });
  await fixturePoll(page, fx);
  await textUntil(page, '#banner-offline', 'Offline', 'disclosed offline feedback');
  await fixturePoll(page, fx);
  await textUntil(page, '#banner-offline', 'Offline', 'disclosed offline feedback survives another poll');
  await textUntil(page, '#submission-unknown', 'Outcome unknown', 'saved submission survives offline polls');
  const reachable = async (selectors) => {
    check((await detailGeometry(page)).timeline > 0, 'safety feedback removed the timeline');
    for (const sel of selectors) {
      await page.locator(sel).scrollIntoViewIfNeeded();
      check(await page.locator(sel).evaluate((el) => {
        const r = el.getBoundingClientRect();
        let top = 0, bottom = innerHeight;
        for (let p = el.parentElement; p; p = p.parentElement) {
          if (['auto', 'scroll', 'hidden'].includes(getComputedStyle(p).overflowY)) {
            const b = p.getBoundingClientRect(); top = Math.max(top, b.top); bottom = Math.min(bottom, b.bottom);
          }
        }
        return r.top >= top - 1 && r.bottom <= bottom + 1;
      }), `${sel} clipped by the reduced-height layout`);
    }
  };
  await reachable(['#banner-offline .link-button', '#submission-retry', '#submission-discard', '#composer-input', '#composer-send', '#composer-prompts']);
  await detailContrast(page, `unknown/offline ${width} ${scheme}`);
  await touchTargets(page, 'safety feedback');
  await noClippedControls(page, 'safety feedback');
  await fixturePoll(page, fx);
  await textUntil(page, '#banner-offline', 'Offline', 'offline feedback remains after safety inspection');
  await textUntil(page, '#submission-unknown', 'Outcome unknown', 'saved submission remains after safety inspection');
  check(fx.count('/api/agent/prompt') === 1, 'disclosure/safety layout replayed a prompt');
  fx.fail.delete('/api/history');
  await fixturePoll(page, fx);
  await until('disclosed offline recovery', async () => !(await exists(page, '#banner-offline')));
  await textUntil(page, '#submission-unknown', 'Outcome unknown', 'saved submission survives history recovery');
  check(fx.count('/api/agent/prompt') === 1, 'history recovery replayed a prompt');
  await page.locator('#submission-retry').scrollIntoViewIfNeeded();
  await page.click('#submission-retry');
  await until('same-id retry resolved', async () => !(await exists(page, '#submission-unknown')));
  const [first, retry] = fx.bodies('/api/agent/prompt');
  check(first.submission_id === retry.submission_id && first.text === retry.text, 'safety retry changed identity');
  fx.prompt = 'rejected';
  await page.fill('#composer-input', 'Rejected prompt');
  await page.click('#composer-send');
  await textUntil(page, '#submission-failed', 'Refused', 'definite error feedback');
  await reachable(['#submission-failed .link-button']);
  await detailContrast(page, `failed ${scheme}`);
  await page.click('#submission-failed .link-button');
  // A refusal naming an unconfirmed earlier submission offers an explicit discard; the draft stays.
  fx.prompt = 'unconfirmed';
  await page.fill('#composer-input', 'Blocked prompt');
  await page.click('#composer-send');
  await textUntil(page, '#submission-failed', 'without a submission', 'unconfirmed refusal offers discard');
  await reachable(['#submission-discard-unconfirmed']);
  await page.click('#submission-discard-unconfirmed');
  await textUntil(page, '#submission-notice', 'Discarded the unconfirmed submission', 'discard notice');
  check(fx.count('/api/agent/discard-submission') === 1 && await valueOf(page, '#composer-input') === 'Blocked prompt',
    'discarding the unconfirmed submission resent or lost the draft');
  await page.click('#submission-notice .link-button');
  await page.click('#composer-prompts');
  await textUntil(page, '#sheet-prompts', 'Run the tests', 'past prompts sheet');
  await detailContrast(page, `past prompts ${scheme}`);
  await page.keyboard.press('Escape');
  await page.click('#overflow-button');
  await sheetReady(page, 'sheet-overflow', 'actions sheet focus');
  await detailContrast(page, `actions ${scheme}`);
  await page.click('#action-interrupt');
  await sheetReady(page, 'sheet-interrupt-confirm', 'interrupt confirmation');
  await detailContrast(page, `danger confirmation ${scheme}`);
  await page.keyboard.press('Escape');
  // Exercise the actual persistence warning with a denied browser storage write.
  await page.evaluate(() => {
    window.__yinzOriginalSetItem = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key.includes('submission')) throw new DOMException('Fixture quota exceeded', 'QuotaExceededError');
      return window.__yinzOriginalSetItem.call(this, key, value);
    };
  });
  await page.fill('#composer-input', 'Persistence warning draft');
  await textUntil(page, '#submission-persistence', 'not saving drafts', 'persistence feedback');
  await detailContrast(page, `persistence ${scheme}`);
  await reachable(['#composer-input', '#composer-prompts']);
  await page.evaluate(() => { Storage.prototype.setItem = window.__yinzOriginalSetItem; });
  await page.fill('#composer-input', 'Recovered persistent draft');
  // A draft that is not being typed does not follow the agent to its new conversation.
  await page.locator('#composer-input').blur();
  fx.retarget = true;
  await fixturePoll(page, fx);
  await textUntil(page, '#banner-retargeted', 'new run', 'retarget feedback');
  await textUntil(page, '.stale-submissions', /new run|earlier conversation|identity changed/, 'stale draft feedback');
  await reachable(['.submission-adopt', '.submission-discard-stale', '#composer-input']);
  await detailContrast(page, `stale submissions ${scheme}`);
}

async function issueCardLabels(open) {
  const { page, fx } = await open();
  fx.rows = ['SW-347', 'SW-348'].map((issue, index) =>
    row(fx, `live:dev:${7 + index}`, 'idle', { title: 'Fix tests', badges: [{ text: issue, tone: 'info' }] }));
  await openList(page);
  await page.focus('#menu-button');
  for (const [index, issue] of ['SW-347', 'SW-348'].entries()) {
    await page.keyboard.press('Tab');
    const link = page.getByRole('link', { name: `Open [${7 + index}] Fix tests, Idle, ${issue}`, exact: true });
    check(await isFocused(link), `Tab did not identify the card for ${issue}`);
  }
}

async function issueHeaderFocus(open, width) {
  const { page, fx } = await open(width ? { viewport: { width, height: 800 } } : {});
  fx.header = 'issue';
  const link = page.getByRole('link', { name: 'SW-347', exact: true });
  if (width) {
    // The Right Inspector's Info card hosts the same header markup.
    await openDetail(page, detailHash('run-7', 'details'));
    await expectInspector(page, true, `tab=details opens the inspector at ${width}px`);
    await textUntil(page, '#detail-inspector #detail-header-html', 'SW-347', 'issue link in the inspector');
    await link.focus();
  } else {
    await openDetail(page);
    await page.click('#tab-details');
    await until('Details tab selected', () => hashOf(page) === detailHash('run-7', 'details'));
    await disclosure(page, true);
    await page.focus('#detail-information');
    await page.keyboard.press('Tab');
    check(await isFocused(link), 'Tab did not reach the issue link');
  }

  fx.live.activity = 'Reviewing the changes';
  await fixturePoll(page, fx);
  await textUntil(page, '#detail-header-html', fx.live.activity, 'refreshed header activity');
  check(await isFocused(link), 'updating activity dropped focus from the issue link');
  await page.keyboard.press('Enter');
  await until('Enter opens the issue Timeline', () => hashOf(page) === detailHash());

  await link.focus();
  fx.live.ref = { ...REF7B }; // Same pane, run and link markup, different conversation.
  await fixturePoll(page, fx);
  check(!(await isFocused(link)), 'a replacement conversation inherited focus');
  await link.focus();
  fx.issueHref = detailHash('run-6', 'timeline') + '&bind=0';
  await fixturePoll(page, fx);
  check(await link.getAttribute('href') === fx.issueHref && !(await isFocused(link)),
    'a different link destination inherited focus');
}

async function detailFallbacks(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 480 } });
  await openDetail(page);
  await disclosure(page, true);
  for (const variant of ['wrapped', 'custom', 'absent']) {
    fx.header = variant;
    await fixturePoll(page, fx);
    check(await page.getAttribute('#detail-information-toggle', 'aria-expanded') === 'true', 'header variant reset disclosure');
    if (variant === 'absent') {
      check(!(await exists(page, '#detail-header-html')), 'missing header rendered details');
      await textUntil(page, '#usage', 'Weekly · 9%', 'missing header lost the usage column');
    }
    else {
      await page.focus('#detail-information');
      await page.keyboard.press('End');
      await page.locator('#custom-information').scrollIntoViewIfNeeded();
      check(await page.locator('#custom-information').isVisible(), 'custom hook control unreachable');
      await disclosure(page, false);
      await page.focus('#detail-information-toggle');
      await page.keyboard.press('Tab');
      check(await activeId(page) === 'overflow-button', 'collapsed custom link/action focusable');
      await disclosure(page, true);
    }
    await noHorizontalOverflow(page, variant);
  }
  for (const state of ['busy', 'idle', 'waiting']) {
    fx.live = { state, wait_needs_a_person: state === 'waiting' };
    await fixturePoll(page, fx);
    await until('live labelled state', () => exists(page, `.detail-summary .state-${state}`));
    await detailContrast(page, `state ${state}`);
  }
  fx.header = 'short';
  const checkout = 'review-'.repeat(20);
  fx.live = { title: '', directory: '/src/' + checkout, model: 'gpt-5', effort: 'high', state: 'paused', host: 'remote host', current_session: false, session: 'peer', focused: true };
  await fixturePoll(page, fx);
  check((await textOf(page, '.detail-summary .state-text')) === 'paused', 'unknown state lost label');
  check((await textOf(page, '.detail-summary .header-title')) === `[7] ${headerFields(fx, 'run-7').name}`, 'header name fallback lost');
  await textUntil(page, '#run-context .run-worktree', 'Worktree: ' + checkout, 'live checkout in title');
  await textUntil(page, '#run-context .run-model', 'gpt-5', 'live model in title');
  await textUntil(page, '#run-context .run-effort', 'high', 'live effort in title');
  check(await page.locator('#run-context .run-model, #run-context .run-effort').evaluateAll(
    (fields) => fields.every((field) => field.scrollWidth <= field.clientWidth)), 'long checkout clipped the settings');
  check((await page.title()).includes(checkout + ' · main · gpt-5 · high'), 'browser title omits run context');
  check((await page.title()).startsWith(`[7] ${headerFields(fx, 'run-7').name} · `), 'browser title omits the pane number');
  // The palette's identity line: provider, state, host and pane ID.
  await textUntil(page, '#detail-header-html .agent-header-identity', '@remote host', 'identity host');
  const identity = await textOf(page, '#detail-header-html .agent-header-identity');
  for (const part of ['codex', 'needs input', '[7]']) check(identity.includes(part), `identity missing ${part}`);
  check((await textOf(page, '#detail-header-html .agent-header-task')) === 'Taskediting', 'task does not prefer live activity');
  await textUntil(page, '#detail-header-html .agent-header-model', 'gpt-5', 'live model');
  await textUntil(page, '#detail-header-html .agent-header-effort', 'high', 'live effort');
  for (const status of ['unavailable', 'unsupported', 'expired', 'error']) {
    fx.usage = {
      usage: { provider: 'codex', status, windows: [], message: 'Fixture usage explanation' },
      display: { weekly_label: 'Weekly · stale', value: null, remaining: null, stale: true, short: '', other: [], compact: 'Fixture usage explanation', reset: '' },
    };
    await fixturePoll(page, fx, '/api/usage');
    check(await page.locator('#usage .usage-compact').innerText() === 'Fixture usage explanation', `usage ${status} feedback missing`);
  }
  // Usage transport errors are also discoverable inside the disclosure.
  fx.fail.set('/api/usage', { mode: 'reply', times: 1, status: 503, body: { error: { message: 'Usage transport error' } } });
  await page.reload();
  await until('reloaded summary', () => exists(page, '#detail-information-toggle'));
  check(await page.getAttribute('#detail-information-toggle', 'aria-expanded') === 'false', 'reload retained disclosure');
  await disclosure(page, true);
  await textUntil(page, '#usage', 'Usage transport error', 'usage HTTP error');
  fx.gone = true;
  await fixturePoll(page, fx);
  await textUntil(page, '#banner-agent-gone', 'gone', 'gone agent banner');
  check(await textOf(page, '.detail-summary .header-title') === headerFields(fx, 'run-7').name, 'gone agent retained a pane number');
  check(!(await exists(page, '#overflow-button')), 'gone agent retained actions');
  await page.click('#tab-details');
  await page.click('#details-previous');
  await textUntil(page, '#banner-stored', 'stored', 'stored run');
  check(await page.getAttribute('#detail-information-toggle', 'aria-expanded') === 'false', 'new stored view retained disclosure');
  await disclosure(page, true);
  check(!(await exists(page, '#composer-input')), 'stored run offered composer');
  await page.evaluate(() => { location.hash = '#/'; });
  await until('list after stored view', () => exists(page, '.list-main'));
  fx.gone = false;
  fx.rows = [row(fx, AGENT_ID, 'waiting', { run: '', title: 'No recorded run', model: 'gpt-5', effort: 'high' })];
  await domClick(page, '#list-refresh');
  await textUntil(page, '.agent-card .agent-meta', 'codex · gpt-5 · high', 'agent settings on card');
  const label = await page.getAttribute('.agent-open-area', 'aria-label');
  check(label.includes('Model gpt-5, Effort high'), 'card label omits agent settings');
  await page.evaluate((h) => { location.hash = h; }, `#/a/${encodeURIComponent(AGENT_ID)}`);
  await until('waiting no-run screen', () => exists(page, '.xterm-rows'));
  check(await page.getAttribute('#detail-information-toggle', 'aria-expanded') === 'false', 'no-run view not collapsed');
  await disclosure(page, true);
  check(await textOf(page, '#detail-information .information-empty') === 'No recorded run.', 'no-run placeholder missing');
  await textUntil(page, '#detail-information', 'Model: gpt-5', 'unrecorded agent model');
  await textUntil(page, '#detail-information', 'Effort: high', 'unrecorded agent effort');
  check(await exists(page, '#composer-input'), 'no-run live composer missing');
}

async function cachedAgentList(open) {
  const { page, fx } = await open({ viewport: { width: 375, height: 480 } });
  const sparse = { ...row(fx, 'live:dev:8', 'idle'), html: '' };
  fx.rows = [row(fx, AGENT_ID, 'waiting'), sparse];
  await openList(page);
  const link = page.locator(`${cardSelector(sparse.id)} .agent-open-area`);
  const height = await link.evaluate((el) => el.getBoundingClientRect().height);
  check(height >= 56, `empty agent-row hook left a ${height}px Open link`);

  const message = FILLER.repeat(3).slice(0, 300);
  fx.fail.set('/api/agents', { mode: 'reply', times: Infinity, status: 503,
    body: { error: { code: 'busy', message } } });
  await textUntil(page, '#list-offline', message, 'long retry message after list poll');
  const href = await link.getAttribute('href');
  await link.click();
  await until('cached card opens', () => hashOf(page) === href);
}

async function compactAgentList(open, width, scheme) {
  const { page, fx } = await open({ viewport: { width, height: 844 }, colorScheme: scheme });
  const longReply = FILLER.repeat(6).slice(0, 512);
  fx.fullReply = `${longReply} The reader retains the rest of this response. ${FILLER.repeat(3)}`;
  fx.rows = [
    row(fx, AGENT_ID, 'waiting', { title: 'Review the change', last_reply: { text: 'Ready for your review.', truncated: false } }),
    row(fx, 'live:dev:8', 'busy', { title: 'Refactor parser', last_reply: { text: longReply, truncated: false } }),
    row(fx, 'live:peer:9', 'idle', { title: 'Peer agent', wrapper: true, focused: true, current_session: false,
      session: 'peer', host: 'box', badges: [{ text: '<custom context>', tone: 'info' }], last_reply: { text: 'Upstream preview', truncated: true } }),
  ];
  await openList(page);
  // COOP navigation can drop Firefox media emulation; verify the actual content viewport
  // and theme after login, before measuring any typography or colours.
  await page.emulateMedia({ colorScheme: scheme });
  check(await page.evaluate(({ width, scheme }) => innerWidth === width && matchMedia('(prefers-color-scheme: dark)').matches === (scheme === 'dark'), { width, scheme }), 'wrong viewport or colour scheme');
  const reference = cardSelector('live:dev:8');
  const metrics = await page.evaluate((sel) => {
    const card = document.querySelector(sel);
    const title = card.querySelector('.agent-title');
    const reply = card.querySelector('.agent-reply');
    const ts = getComputedStyle(title), rs = getComputedStyle(reply), cs = getComputedStyle(card);
    const luminance = (colour) => {
      const rgb = colour.match(/[\d.]+/g).slice(0, 3).map((v) => Number(v) / 255).map((v) => v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
      return rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722;
    };
    const contrast = (a, b) => (Math.max(luminance(a), luminance(b)) + 0.05) / (Math.min(luminance(a), luminance(b)) + 0.05);
    return {
      header: document.getElementById('list-header').getBoundingClientRect().height,
      height: card.getBoundingClientRect().height, replyHeight: reply.getBoundingClientRect().height,
      lineHeight: parseFloat(rs.lineHeight), titleSize: ts.fontSize, replySize: rs.fontSize,
      titleColour: ts.color, replyColour: rs.color, titleContrast: contrast(ts.color, cs.backgroundColor),
      replyContrast: contrast(rs.color, cs.backgroundColor), text: reply.textContent,
      clamp: rs.webkitLineClamp,
    };
  }, reference);
  check(metrics.header <= 56, `Agents header too tall: ${metrics.header}px at ${width}px`);
  check(metrics.titleColour !== metrics.replyColour, 'task and response colours are identical');
  check(metrics.titleContrast >= 4.5 && metrics.replyContrast >= 4.5, `low text contrast: ${JSON.stringify(metrics)}`);
  check(metrics.titleSize === '16px' && metrics.replySize === '14px', 'unexpected title/reply typography');
  check(metrics.clamp === '3' && metrics.replyHeight <= metrics.lineHeight * 3 + 1, `reply exceeds three lines: ${JSON.stringify(metrics)}`);
  check(metrics.text === `${longReply.slice(0, 160)}…`, 'long preview lost its character cap or ellipsis cue');
  check(metrics.height < (width === 320 ? 240 : 220), `reference card too tall: ${metrics.height}px at ${width}px`);
  check(await textOf(page, `${cardSelector(AGENT_ID)} .agent-reply`) === 'Ready for your review.', 'short reply changed');
  check(JSON.stringify(await page.locator('.list-main .state-text:visible').allTextContents()) === JSON.stringify(['Needs you', 'Working']), 'card state badges missing or reordered');
  check(await page.getByRole('link', { name: 'Open [7] Review the change, Needs you', exact: true }).count() === 1, 'card link label omits the agent state');
  check(await page.locator('.list-main .agent-status:visible').count() === 0, 'duplicate default status visible through a wrapper');
  check(await page.evaluate(() => getComputedStyle(document.querySelector('.card-needs-person')).borderLeftColor !== getComputedStyle(document.querySelector('.card-busy')).borderLeftColor), 'needs-person emphasis lost');
  await noHorizontalOverflow(page, `compact list ${width}px ${scheme}`);
  await noClippedControls(page, `compact list ${width}px ${scheme}`);
  await touchTargets(page, `compact list ${width}px ${scheme}`);
  fs.mkdirSync(RESULTS_DIR, { recursive: true });
  await page.screenshot({ path: path.join(RESULTS_DIR, `compact-list-${width}-${scheme}.png`), fullPage: true });
  console.log(`compact list ${width}px ${scheme}: card ${metrics.height}px; reply ${metrics.replyHeight}px; title/reply contrast ${metrics.titleContrast.toFixed(2)}/${metrics.replyContrast.toFixed(2)}`);

  await switchGroup(page, 'peer', 0);
  check(await textOf(page, `${cardSelector('live:peer:9')} .agent-reply`) === 'Upstream preview…', 'upstream truncation cue missing');
  check(await textOf(page, '.list-main .state-text') === 'Idle', 'peer card state badge missing');
  for (const sel of ['.custom-row .badge', '.badge-focused', '.badge-peer', '.badge-host', '.agent-glyph']) check(await exists(page, sel), `missing context ${sel}`);
  check((await textOf(page, '.custom-row .badges')).includes('<custom context>'), 'custom badge was not preserved as text');
  await switchGroup(page, 'browser-check', 0);

  // Keyboard focus must remain visible and Enter must activate the card itself.
  await page.focus('#list-next-waiting');
  for (const id of ['start-agent', 'switch-group', 'list-refresh', 'menu-button']) {
    await page.keyboard.press('Tab');
    check(await activeId(page) === id, `${id} missing from tab order`);
  }
  await page.keyboard.press('Tab');
  check(await page.evaluate(() => document.activeElement.matches('.agent-open-area') && parseFloat(getComputedStyle(document.activeElement).outlineWidth) >= 2), 'card keyboard focus indication missing');
  await page.keyboard.press('Enter');
  // The card names no tab. The page opens Term once it knows there is nothing to answer in Timeline.
  await until('card opens waiting screen', async () => hashOf(page) === `#/a/${encodeURIComponent(AGENT_ID)}?run=run-7`
    && await exists(page, '#tab-term[aria-selected="true"]') && exists(page, '.xterm-rows'));
  check((await textOf(page, '#detail-header .state-badge')).includes('Needs you'), 'detail state badge missing');
  await domClick(page, '#tab-timeline');
  await until('full response in timeline', async () => (await textOf(page, '#timeline')).includes(fx.fullReply));
  check(await page.evaluate(() => [...document.querySelectorAll('#timeline .event-body')].every((el) => getComputedStyle(el).webkitLineClamp !== '3')), 'list clamp leaked to timeline');
  // Phones read in a sheet; 1024 px reads in the inspector drawer's Reader tab.
  const readerSel = width < 720 ? '#sheet-reader' : '#inspector-panel-reader';
  await domClick(page, '.event-read');
  await until('full response in reader', async () => ((await textOf(page, readerSel)) || '').includes(fx.fullReply));
  check(await page.evaluate((sel) => [...document.querySelectorAll(`${sel} p`)].some((el) => getComputedStyle(el).webkitLineClamp !== '3' && el.getBoundingClientRect().height > parseFloat(getComputedStyle(el).lineHeight) * 3), readerSel), 'reader response was visually capped');
  if (width < 720) await sheetReady(page, 'sheet-reader', 'focus inside full response reader');
  else await inspectorReaderReady(page, fx.fullReply, 'focus on the Reader tab');
  await page.keyboard.press('Escape');
  await until('reader closes', async () => !(await exists(page, readerSel)));
  if (width < 720) await domClick(page, '#detail-back');
  else {
    check(!await exists(page, '#detail-back'), 'split detail retained the phone Back button');
    await page.goBack();
  }
  await until('return to list', async () => hashOf(page) === groupRoute('browser-check', 0) && await exists(page, cardSelector(AGENT_ID)));

  // Edge cases retain useful text, including long unbroken metadata, without empty rows.
  fx.rows = [
    row(fx, AGENT_ID, 'waiting', { title: 'Long task 界🙂 '.repeat(18), project: 'project'.repeat(30), branch: 'branch'.repeat(30), last_reply: null }),
    row(fx, 'live:dev:10', 'busy', { title: '界🙂'.repeat(100), provider: '', project: '', branch: '', last_reply: { text: '界🙂'.repeat(256), truncated: false } }),
    row(fx, 'live:dev:11', 'idle', { last_reply: { text: '', truncated: false } }),
    row(fx, 'live:dev:12', 'idle', { last_reply: undefined }),
    row(fx, 'live:dev:13', 'idle', { last_reply: { text: ' \n\t', truncated: true } }),
    row(fx, 'live:dev:14', 'paused', { title: 'Unknown state', status: 'paused', last_reply: null }),
  ];
  await domClick(page, '#list-refresh');
  await until('edge-case rows', () => exists(page, cardSelector('live:dev:14')));
  const edge = await page.evaluate(() => {
    const card = document.querySelector('.agent-card[data-agent-id="live:dev:10"]');
    const title = card.querySelector('.agent-title');
    const meta = card.querySelector('.agent-meta');
    return {
      title: title.textContent, titleWrapped: title.getBoundingClientRect().height > parseFloat(getComputedStyle(title).lineHeight) * 2,
      titleUnclipped: title.scrollHeight <= title.clientHeight + 1,
      metaHidden: getComputedStyle(meta).display === 'none', reply: card.querySelector('.agent-reply').textContent,
      replies: document.querySelectorAll('.list-main .agent-reply').length,
      longMeta: document.querySelector('.card-waiting .agent-meta').textContent,
    };
  });
  check(edge.title === `[10] ${'界🙂'.repeat(100)}` && edge.titleWrapped && edge.titleUnclipped, 'long Unicode title lost or clipped');
  check(edge.metaHidden && edge.replies === 1, 'empty metadata/reply occupied a row');
  check(edge.reply === `${'界🙂'.repeat(80)}…`, 'Unicode reply preview damaged');
  check(edge.longMeta.includes('project'.repeat(30)) && edge.longMeta.includes('branch'.repeat(30)), 'long metadata lost');
  check(await page.locator(`${cardSelector('live:dev:14')} .agent-status`).isVisible() && (await textOf(page, `${cardSelector('live:dev:14')} .state-badge`)).includes('paused'), 'unknown state label missing');
  await noHorizontalOverflow(page, `long content ${width}px ${scheme}`);
  await noClippedControls(page, `long content ${width}px ${scheme}`);
  await touchTargets(page, `long content ${width}px ${scheme}`);
  await noInjection(page);

  // A successful zero-agent response is distinct from network errors and empty replies.
  fx.rows = [];
  await domClick(page, '#list-refresh');
  await until('successful empty list', () => exists(page, '#list-empty'));
  check(await textOf(page, '#list-empty') === 'No agents in this group.', 'empty group explanation missing');
  check(!(await exists(page, '.agent-section')) && !(await exists(page, '#list-offline')), 'empty list retained cards or an error');
  fx.rows = null;
  await domClick(page, '#list-refresh');
  await until('populated list recovers', () => exists(page, cardSelector(AGENT_ID)));
}

const selectedCard = '.agent-card:has(.agent-open-area[aria-current="page"])';

async function expectSelection(page, row, tab) {
  await until(`selected card ${row.id} and ${tab} panel`, async () =>
    await page.locator(selectedCard).count() === 1 &&
    await page.locator(selectedCard).getAttribute('data-agent-id') === row.id &&
    await page.locator(`#tab-${tab}[aria-selected="true"]`).count() === 1);
}

async function desktopSplitListPosition(open) {
  const { page, fx } = await open({ viewport: { width: 719, height: 720 } });
  fx.rows = Array.from({ length: 30 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle'));
  await openList(page);
  const group = groupRoute('browser-check', 0);
  await page.evaluate(() => window.scrollTo(0, 1250));
  check(await page.evaluate(() => window.scrollY) === 1250, 'phone list did not reach the starting offset');

  await page.setViewportSize({ width: 720, height: 720 });
  const pane = page.locator('.split-view > .list-page');
  await until('split list inherits document scroll', () => pane.evaluate((el) => Math.abs(el.scrollTop - 1250) <= 1));
  check(hashOf(page) === group, 'widening changed the group URL');
  await expectSelection(page, fx.rows[0], 'timeline');

  await pane.evaluate((el) => { window.workbenchList = el; });
  for (const width of [1099, 1100, 1280, 1099]) {
    await page.setViewportSize({ width, height: 720 });
    await until(`list scroll at ${width}px`, () => pane.evaluate((el, desktop) =>
      el === window.workbenchList && Math.abs(el.scrollTop - 1250) <= 1 &&
      !!document.querySelector('#workbench-bar') === desktop, width >= 1100));
    await expectSelection(page, fx.rows[0], 'timeline');
  }

  await pane.evaluate((el) => { el.scrollTop = 800; });
  await page.setViewportSize({ width: 719, height: 720 });
  await until('phone list inherits pane scroll', () => page.evaluate(() =>
    !document.querySelector('.split-view') && Math.abs(window.scrollY - 800) <= 1));
  check(hashOf(page) === group, 'narrowing changed the group URL');

  await page.setViewportSize({ width: 1100, height: 720 });
  await until('direct phone to workbench resize preserves list scroll', () => pane.evaluate((el) =>
    !!document.querySelector('#workbench-bar') && Math.abs(el.scrollTop - 800) <= 1));
  const href = await pane.locator('.agent-open-area').nth(8).getAttribute('href');
  await page.evaluate((hash) => { location.hash = hash; }, href);
  await expectSelection(page, fx.rows[8], 'timeline');
  await pane.evaluate((el) => { el.scrollTop = 1750; });
  await page.setViewportSize({ width: 719, height: 720 });
  await page.locator('#detail-back').focus();
  await page.setViewportSize({ width: 1100, height: 720 });
  await until('explicit entry restores its distinct list position and hands off Back focus', () => pane.evaluate((el) =>
    Math.abs(el.scrollTop - 1750) <= 1 && !document.querySelector('#detail-back') && document.activeElement.id === 'main'));
  await page.goBack();
  await until('Back restores the group offset', () => pane.evaluate((el) => Math.abs(el.scrollTop - 800) <= 1));
  await page.goForward();
  await until('Forward restores the explicit detail offset', () => pane.evaluate((el) => Math.abs(el.scrollTop - 1750) <= 1));
  check(hashOf(page) === href, 'Forward lost the explicit detail URL');
  const entry = await page.evaluate(() => history.state.yinzIndex);
  const original = fx.rows[8];
  fx.rows[8] = { ...original, tab_group: { id: 2, name: 'Moved after Forward' } };
  await domClick(page, '#list-refresh');
  await textUntil(page, '#agent-group-title', 'Moved after Forward', 'the selected agent moves after a history restore');
  fx.rows[8] = original;
  await domClick(page, '#list-refresh');
  await until('Agents reveals the returning card after Forward', () => pane.evaluate((el) => {
    const heading = el.querySelector('#agent-group-title').getBoundingClientRect();
    const card = el.querySelector('.agent-open-area[aria-current="page"]')?.getBoundingClientRect();
    return JSON.parse(el.dataset.listGroup)[1] === 0 && card && card.top >= heading.bottom - 1
      && card.bottom <= el.getBoundingClientRect().bottom + 1;
  }));
  check(hashOf(page) === href && await page.evaluate(() => history.state.yinzIndex) === entry,
    'the Agents group updates changed the restored detail entry');
  const revealedTop = await pane.evaluate((el) => el.scrollTop);
  await page.goBack();
  await until('Back still restores the group offset', () => pane.evaluate((el) => Math.abs(el.scrollTop - 800) <= 1));
  await page.goForward();
  await until('Forward restores the updated detail offset', () => pane.evaluate((el, top) =>
    Math.abs(el.scrollTop - top) <= 1, revealedTop));
  check(hashOf(page) === href, 'the second Forward lost the detail URL');
  await page.goBack();
  // Wider cards on the phone can wrap less text than the narrow desktop list.
  fx.rows = fx.rows.map((agent) => ({
    ...agent,
    html: agent.html.replace('</strong>', ` ${'a longer agent title that wraps in the desktop list '.repeat(2)}</strong>`),
  }));
  await fixturePoll(page, fx, '/api/agents');
  await textUntil(page, '.agent-card:first-child .agent-title', 'a longer agent title', 'cards with different scroll extents');
  const bottom = await pane.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
    return el.scrollTop;
  });
  await page.setViewportSize({ width: 719, height: 720 });
  await until('a shorter scroll extent clamps the restored list offset', () => page.evaluate((top) => {
    const root = document.scrollingElement;
    const max = root.scrollHeight - root.clientHeight;
    return !document.querySelector('.split-view') && top > max && Math.abs(root.scrollTop - max) <= 1;
  }, bottom));
}

function focusedListCardVisible(card, hitTest = false) {
  return card.evaluate((el, hitTest) => {
    const rect = el.getBoundingClientRect();
    const pane = el.closest('.list-page');
    const wide = pane.parentElement.classList.contains('split-view');
    const paneTop = wide ? pane.getBoundingClientRect().top + pane.clientTop : 0;
    const paneBottom = wide ? paneTop + pane.clientHeight : window.innerHeight;
    // The whole sticky heading, as revealOffset measures it, including the desktop filter.
    const heading = el.closest('.agent-section').querySelector(':scope > .section-title').getBoundingClientRect();
    if (el !== document.activeElement || rect.top < Math.max(paneTop, heading.bottom) - 1 ||
      rect.bottom > paneBottom + 1) return false;
    if (!hitTest) return true;
    return [
      [rect.left + 3, rect.top + 3], [rect.right - 3, rect.top + 3],
      [rect.left + 3, rect.bottom - 3], [rect.right - 3, rect.bottom - 3],
      [(rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2],
    ].every(([x, y]) => el.contains(document.elementFromPoint(x, y)));
  }, hitTest);
}

async function workbenchResizeCardFocus(open) {
  const { page, fx } = await open({ viewport: { width: 1100, height: 720 } });
  const waiting = row(fx, AGENT_ID, 'waiting');
  const filler = Array.from({ length: 24 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle', {
    title: 'A longer agent title that wraps in a narrower list '.repeat(3),
  }));
  fx.rows = [...filler, waiting, row(fx, 'live:dev:50', 'idle')];
  await openList(page);
  const group = hashOf(page);
  const card = page.locator(`${cardSelector(waiting.id)} .agent-open-area`);
  async function activateNext() {
    await page.focus('#list-next-waiting');
    await page.keyboard.press('Enter');
    await until('Next focuses the waiting card at the bottom of the viewport', () => card.evaluate((el) =>
      el === document.activeElement && Math.abs(el.getBoundingClientRect().bottom - window.innerHeight) <= 1));
  }
  // A desktop Next would open the agent, and a phone shows no list beside it.
  await card.focus();
  await until('the waiting card is focused and visible', () => focusedListCardVisible(card));
  await page.setViewportSize({ width: 1099, height: 720 });
  await page.locator('.split-view #list-header').waitFor();
  await until('the focused card stays visible in split', () => focusedListCardVisible(card));
  await page.setViewportSize({ width: 719, height: 720 });
  await page.locator('.split-view').waitFor({ state: 'detached' });
  await page.evaluate(() => window.scrollTo(0, 0));
  await activateNext();
  await page.setViewportSize({ width: 1100, height: 720 });
  await page.locator('#workbench-bar').waitFor();
  await until('the focused card stays visible after a direct phone to workbench resize', () => focusedListCardVisible(card));

  const pane = page.locator('.split-view > .list-page');
  await pane.evaluate((el) => { el.scrollTop = 300; });
  await nextFrame(page);
  check(await card.evaluate((el) => el === document.activeElement && el.getBoundingClientRect().top > window.innerHeight),
    'the user could not scroll the focused card out of sight');
  await page.setViewportSize({ width: 1099, height: 720 });
  await page.locator('.split-view #list-header').waitFor();
  await until('resize keeps the offset when the focused card was scrolled out of view', () => pane.evaluate((el) =>
    Math.abs(el.scrollTop - 300) <= 1));
  check(hashOf(page) === group && await card.evaluate((el) => el === document.activeElement),
    'resize moved focus or navigated away from the group');
}

async function workbenchResizeGroupUpdates(open) {
  const { page, fx } = await open({ viewport: { width: 1100, height: 720 } });
  fx.rows = Array.from({ length: 32 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle'));
  const original = fx.rows[8];
  await openList(page);
  const pane = page.locator('.split-view > .list-page');
  const href = await pane.locator('.agent-open-area').nth(8).getAttribute('href');
  await page.evaluate((hash) => { location.hash = hash; }, href);
  await expectSelection(page, original, 'timeline');
  const entry = await page.evaluate(() => history.state.yinzIndex);
  await pane.evaluate((el) => { el.scrollTop = 1950; });
  await page.setViewportSize({ width: 1099, height: 720 });
  await until('split restores the outgoing desktop offset', () => pane.evaluate((el) =>
    !!document.getElementById('list-header') && Math.abs(el.scrollTop - 1950) <= 1));

  fx.rows[8] = { ...original, tab_group: { id: 2, name: 'Moved' } };
  await domClick(page, '#list-refresh');
  await textUntil(page, '#agent-group-title', 'Moved', 'the selected agent moves to a different group');
  fx.rows[8] = original;
  await domClick(page, '#list-refresh');
  await until('group update reveals the selected card instead of replaying the resize', () => pane.evaluate((el) => {
    const heading = el.querySelector('#agent-group-title').getBoundingClientRect();
    const card = el.querySelector('.agent-open-area[aria-current="page"]')?.getBoundingClientRect();
    return JSON.parse(el.dataset.listGroup)[1] === 0 && card && card.top >= heading.bottom - 1
      && card.bottom <= el.getBoundingClientRect().bottom + 1;
  }));
  check(hashOf(page) === href && await page.evaluate(() => history.state.yinzIndex) === entry,
    'the Agents group updates changed the explicit detail entry');
}

async function pendingPhoneTab(open, run, retarget = false) {
  const { page, fx } = await open({ viewport: { width: 375, height: 720 } });
  fx.retarget = retarget;
  fx.rows = [row(fx, AGENT_ID, 'waiting', retarget ? {} : { run })];
  await page.addInitScript((path) => { window.__yinzHoldResponse = path; }, run ? '/api/history' : '/api/agents');
  await openApp(page, detailHash(run, 'term'));
  await waitForHeldResponse(page);
  await page.click('#tab-timeline');
  await until('Timeline chosen while connecting', () => hashOf(page) === detailHash(run, 'timeline'));
  await releaseResponse(page);
  await until('agent confirmed', () => exists(page, '#composer-input'));
  await page.click('#detail-back');
  await page.click(`${cardSelector(AGENT_ID)} .agent-open-area`);
  await until('reopened agent confirmed', () => exists(page, '#composer-input'));
  if (retarget) {
    await until('replacement uses its own waiting default', () => exists(page, '#tab-term[aria-selected="true"]'));
    return;
  }
  check(hashOf(page) === detailHash(run, 'timeline') && await exists(page, '#tab-timeline[aria-selected="true"]'),
    'returning to the agent lost the Timeline choice made while connecting');
}

async function desktopAgentTabs(open) {
  const { page, fx } = await open({ viewport: { width: 1440, height: 780 } });
  const first = row(fx, AGENT_ID, 'waiting');
  const second = row(fx, 'live:dev:8', 'busy');
  fx.rows = [first, second];
  await openList(page);
  const select = (agent) => page.click(`${cardSelector(agent.id)} .agent-open-area`);
  await expectSelection(page, first, 'term');
  await page.click('#tab-split');
  await expectSelection(page, first, 'split');
  await select(second);
  await expectSelection(page, second, 'timeline');
  await page.click('#tab-term');
  await expectSelection(page, second, 'term');
  await select(first);
  await expectSelection(page, first, 'split');
  await page.click('#tab-timeline');
  await expectSelection(page, first, 'timeline');
  await select(second);
  await expectSelection(page, second, 'term');
  await select(first);
  await expectSelection(page, first, 'timeline');
  check(hashOf(page) === detailHash(first.run, 'timeline'), 'waiting card lost the explicit Timeline choice');

  const replacement = row(fx, second.id, 'busy', {
    ref: { ...second.ref, session_id: 'conv-2' }, run: 'run-8b',
  });
  fx.rows = [first, replacement];
  await fixturePoll(page, fx, '/api/agents');
  await until('replacement card links to its new run', () =>
    page.locator(`${cardSelector(second.id)} .agent-open-area`).evaluate((el) => el.hash.includes('run-8b')));
  fx.live = replacement;
  await select(replacement);
  await expectSelection(page, replacement, 'timeline');
  check(hashOf(page) === detailHash(replacement.run, 'timeline', replacement.id),
    'replacement inherited the previous conversation’s Term choice');
}

async function desktopSplitNavigation(open) {
  const { page, fx } = await open({ viewport: { width: 719, height: 720 } });
  const local = row(fx, AGENT_ID, 'waiting');
  const other = row(fx, 'live:dev:8', 'busy');
  const peerGroup = { session: 'peer', current_session: false, tab_group: { id: 3, name: 'Reviews' } };
  const unavailable = row(fx, 'live:peer:1', 'idle', { ...peerGroup, ref: null, run: null });
  const peer = row(fx, 'live:peer:2', 'busy', { ...peerGroup, detail_id: peerSelector('a') });
  fx.rows = [local, other, unavailable, peer];
  await openList(page);
  const group = groupRoute('browser-check', 0);
  const peerHash = groupRoute('peer', 3);
  const length = await page.evaluate(() => history.length);
  check(!await exists(page, '.detail-page'), '719px home showed a detail');
  await page.setViewportSize({ width: 720, height: 720 });
  await expectSelection(page, local, 'term');
  await terminalFits(page);
  check(hashOf(page) === group && await page.evaluate(() => history.length) === length, 'implicit selection changed history');
  check(await page.getByRole('main', { name: 'Agent list' }).isVisible() &&
    await page.getByRole('main', { name: 'Agent detail' }).isVisible(), 'pane landmarks missing');
  const left = await page.locator('.list-page').boundingBox();
  const right = await page.locator('.detail-page').boundingBox();
  check(left.x === 0 && left.width === 300 && right.x === left.width && right.width === 420, '720px pane geometry');
  await noClippedControls(page, '720px split');
  // The drawer holds the details without promoting the preview or touching history.
  await setInspector(page, true);
  await textUntil(page, '#details', 'run-7', 'the inspector drawer shows the preview details');
  check(hashOf(page) === group && await page.evaluate(() => history.length) === length, 'opening the inspector changed history');
  await setInspector(page, false);
  await page.click('#tab-timeline');
  await until('tab selection opens an explicit detail URL', () => hashOf(page) === detailHash('run-7', 'timeline'));
  await expectSelection(page, local, 'timeline');
  await page.goBack();
  await expectSelection(page, local, 'timeline');
  fx.rows = [other, local, unavailable, peer];
  await fixturePoll(page, fx, '/api/agents');
  await expectSelection(page, local, 'timeline');
  await page.setViewportSize({ width: 719, height: 720 });
  await until('group URL returns to mobile list', async () => !await exists(page, '.detail-page'));
  const link = page.locator(`${cardSelector(other.id)} .agent-open-area`);
  const href = await link.getAttribute('href');
  await link.click();
  await textUntil(page, '#timeline', 'Stored run-8 message', 'mobile card opens its timeline');
  check(hashOf(page) === href && !await exists(page, '.list-page'), '719px explicit detail retained the list');
  await page.setViewportSize({ width: 1440, height: 780 });
  await expectSelection(page, other, 'timeline');
  const listWidth = async () => (await page.locator('.list-page').boundingBox()).width;
  check(Math.abs(await listWidth() - 1440 * 0.26) < 1, `1440px list is ${await listWidth()}px wide`);
  check(!await exists(page, '#detail-back'), 'workbench retained the phone Back control');
  // At 1280px and wider the inspector is open with the details beside Timeline.
  await expectInspector(page, true);
  await textUntil(page, '#details', 'run-8', 'selected agent details');
  // A tab=details bookmark keeps Timeline in the center and its own URL.
  const details = detailHash('run-8', 'details', other.id);
  await page.evaluate((hash) => { location.hash = hash; }, details);
  await expectWideDetails(page, other);
  await textUntil(page, '#details', 'run-8', 'tab=details entry details');
  check(hashOf(page) === details, 'the wide tab=details entry rewrote its URL');
  await page.setViewportSize({ width: 719, height: 720 });
  await until('explicit Details survives narrowing', async () => !await exists(page, '.list-page') && await exists(page, '#details'));
  await page.setViewportSize({ width: 720, height: 720 });
  await expectWideDetails(page, other);
  check(!await exists(page, '#detail-back'), 'split retained the phone Back control');
  await page.reload();
  await expectWideDetails(page, other);
  await switchGroup(page, 'peer', 3);
  await expectSelection(page, peer, 'timeline');
  check(!await exists(page, `${cardSelector(unavailable.id)} a`), 'unavailable card unexpectedly linked');
  await page.goBack();
  await expectWideDetails(page, other);
  check(hashOf(page) === details, 'Back lost the explicit tab');
  await page.goForward();
  await expectSelection(page, peer, 'timeline');
  check(hashOf(page) === peerHash, 'Forward lost the peer group');
  const direct = detailHash(peer.run, 'details', peer.detail_id);
  await page.goto(`${ORIGIN}/${direct}`);
  await page.reload();
  await expectWideDetails(page, peer);
  await textUntil(page, '#agent-group-title', 'Reviews', 'direct link opened the peer group');
  fx.rows = [local, other, unavailable];
  await fixturePoll(page, fx, '/api/agents');
  check(!await exists(page, selectedCard), 'departed peer remained selected');
  await page.setViewportSize({ width: 719, height: 720 });
  await until('explicit detail hides the list', async () => !await exists(page, '.list-page'));
  await page.setViewportSize({ width: 720, height: 720 });
  await textUntil(page, '#agent-group-title', 'Reviews', 'resizing retained the last visible group');
  await page.evaluate((hash) => { location.hash = hash; }, details);
  await expectWideDetails(page, other);
  const anotherRun = detailHash('another-run', 'timeline', other.id);
  await page.evaluate((hash) => { location.hash = hash; }, anotherRun);
  await textUntil(page, '#timeline', 'Stored another-run message', 'same agent opens the run in the URL');
  await page.goBack();
  await textUntil(page, '#details', 'run-8', 'Back restores the earlier run and tab for the same agent');
  await page.goForward();
  await textUntil(page, '#timeline', 'Stored another-run message', 'Forward restores the later run and tab');
  const stored = detailHash('archived-run', 'timeline', peer.id) + '&bind=0';
  const replacement = { ...peer, detail_id: null, run: 'replacement-run' };
  fx.rows = [other, local, replacement];
  await page.goto(`${ORIGIN}/${stored}`);
  await textUntil(page, '#timeline', 'Stored archived-run message', 'departed peer stored history');
  await fixturePoll(page, fx, '/api/agents');
  check(hashOf(page) === stored && await exists(page, '#banner-stored') && !await exists(page, selectedCard), 'stored run selected another agent');
  await textUntil(page, '#agent-group-title', 'Default', 'stored detail keeps the default group');
  fx.rows = [other, local];
  await page.evaluate((hash) => { location.hash = hash; }, peerHash);
  await fixturePoll(page, fx, '/api/agents');
  await textUntil(page, '#list-empty', 'No agents in this group.', 'empty group retains its explanation');
  check(!await exists(page, '.detail-page'), 'empty group retained detail controls');

  const legacy = { ...peer, detail_id: null, run: 'run-7' };
  fx.originRun = 'run-5';
  fx.rows = [local, legacy];
  await page.goto(`${ORIGIN}/${detailHash(legacy.run, 'details', legacy.id)}&bind=0`);
  await expectWideDetails(page, legacy);
  fx.rows = [local, { ...legacy, detail_id: peer.detail_id }];
  await fixturePoll(page, fx, '/api/agents');
  await expectWideDetails(page, legacy);
  check(await exists(page, '#banner-stored') && !await exists(page, '#composer-input'),
    'publishing the scoped ID enabled live controls on a stored URL');
  await page.click('#details-previous');
  await expectSelection(page, legacy, 'timeline');
  await page.reload();
  await expectSelection(page, legacy, 'timeline');
  await setInspector(page, true);
  await page.click('#details-origin');
  await expectSelection(page, legacy, 'timeline');
  fx.rows.push({ ...legacy });
  await fixturePoll(page, fx, '/api/agents');
  check(!await exists(page, selectedCard), 'ambiguous source pair retained a selection');
}

async function desktopPreviewRunChange(open) {
  for (const historyFirst of [false, true]) {
    const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
    await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
    const agent = row(fx, AGENT_ID, 'busy');
    fx.rows = [agent];
    await openList(page);
    await textUntil(page, '#timeline', 'Message 45', 'original preview history');
    if (historyFirst) {
      await setInspector(page, true);
      await page.evaluate(() => { window.testDetailPage = document.querySelector('.detail-page'); });
      fx.retarget = true;
      await fixturePoll(page, fx);
      await textUntil(page, '#timeline', 'Retargeted run message 3', 'history retargeted the preview');
    }
    const updated = { ...agent, run: 'run-7b' };
    fx.rows = [updated];
    const card = page.locator(cardSelector(agent.id) + ' .agent-open-area');
    await domClick(page, '#list-refresh');
    await until('card links to the new run', async () => await card.getAttribute('href') === detailHash(updated.run));
    await textUntil(page, '#timeline', 'Retargeted run message 3', 'preview matches the updated card');
    if (historyFirst) {
      check(await page.evaluate(() => document.querySelector('.detail-page') === window.testDetailPage),
        'list update remounted a preview that already showed the new run');
      await expectInspector(page, true, 'list update kept the inspector open');
    }
    await card.click();
    await page.click('#tab-term');
    await until('choosing a tab keeps the new run', () => hashOf(page) === detailHash(updated.run, 'term'));
    await setInspector(page, true);
    await textUntil(page, '#details', 'run-7b', 'promoted preview details show the new run');
  }
}

async function desktopSplitPeerReopen(open) {
  const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  const { published } = peerDetailRows(fx);
  const peer = { ...published, state: 'busy', run: 'peer-retained' };
  fx.rows = [peer];
  await openList(page);
  await expectSelection(page, peer, 'timeline');
  const group = hashOf(page);
  const card = page.locator(cardSelector(peer.id) + ' .agent-open-area');
  const href = await card.getAttribute('href');
  await card.click();
  await saveUnknownPeerPrompt(page, fx);

  for (const back of [true, false]) {
    fx.fail.set('/api/agent/prompt', { mode: 'reply', times: 1, status: 409,
      body: { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } } });
    await page.click('#submission-retry');
    const saved = ['Original attempted prompt', 'Independent edited draft'];
    await assertPeerRecovery(page, saved);
    const posts = fx.count('/api/agent/prompt', 'POST');
    await fixturePoll(page, fx, '/api/agents');
    if (back) {
      await page.goBack();
      await until('Back shows peer group', () => hashOf(page) === group);
      fx.rows = [{ ...peer, run: '' }];
      await fixturePoll(page, fx, '/api/agents');
      await assertPeerRecovery(page, saved);
      fx.rows = [peer];
      await fixturePoll(page, fx, '/api/agents');
    }
    await assertPeerRecovery(page, saved);
    await holdResponse(page, '/api/history');
    await card.press('Enter');
    await waitForHeldResponse(page);
    check(hashOf(page) === href && await page.locator('#tab-term').isDisabled() &&
      !await exists(page, '#composer-input, #submission-retry'), 'peer controls enabled before verification');
    await releaseResponse(page);
    await until('verified peer offers the saved retry', () => exists(page, '#submission-retry'));
    check(await valueOf(page, '#composer-input') === saved[1] && fx.count('/api/agent/prompt', 'POST') === posts,
      'reopening changed the draft or replayed the pending prompt');
  }
}

async function desktopSplitRunlessPeerReopen(open) {
  const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
  await useSlowPolling(page);
  const peer = { ...peerDetailRows(fx).published, run: '' };
  const neighbor = row(fx, 'live:new-peer:8', 'waiting', {
    session: peer.session, current_session: false, tab_group: peer.tab_group, detail_id: peerSelector('b'),
  });
  fx.rows = [peer, neighbor];
  await openList(page);
  const card = page.locator(cardSelector(peer.id) + ' .agent-open-area');
  await card.click();
  await until('runless peer verified', () => page.locator('#composer-input').isEnabled());
  const quickKey = page.locator(cardSelector(peer.id) + ' .quick-key').first();
  fx.fail.set('/api/agent/keys', { mode: 'reply', times: 1, status: 409,
    body: { error: { code: 'target_changed' } } });
  await quickKey.click();
  await textUntil(page, '.detail-page .banners', 'The peer could not be verified', 'list rejection disables Detail');
  check(await quickKey.isDisabled(), 'list allowed a second key after rejection');
  check(await page.locator(cardSelector(neighbor.id) + ' .quick-key').first().isEnabled(),
    'rejecting one peer disabled another card');
  await card.click();
  await until('peer verified after key rejection', () => page.locator('#composer-input').isEnabled());
  await page.locator('#composer-input').fill('Verify this peer');
  fx.fail.set('/api/agent/prompt', { mode: 'reply', times: 1, status: 409,
    body: { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } } });
  await page.click('#composer-send');
  await textUntil(page, '.detail-page .banners', 'The peer could not be verified', 'runless peer rejected');
  await idle(page);
  check(await quickKey.isDisabled(), 'Detail rejection left card keys enabled');

  fx.fail.set('/api/agents', { mode: 'hold', times: 2 });
  await domClick(page, '#list-refresh');
  await until('older Agents read held', () => fx.held.length === 1);
  await card.press('Enter');
  await nextFrame(page);
  check(await quickKey.isDisabled() && await page.locator('#tab-term').isDisabled(), 'cached row enabled a rejected peer on reopen');
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  await until('Agents verification read held', () => fx.held.length === 1);
  check(await page.locator('#tab-term').isDisabled() && !await exists(page, '#composer-input'),
    'a read started before reopening verified the peer');
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  await until('fresh matching response verifies the peer', () => page.locator('#composer-input').isEnabled());
}

async function desktopSplitSharedAgents(open) {
  const { context, page, fx } = await open({ viewport: { width: 390, height: 640 }, clock: true });
  await useSlowPolling(page);
  const agent = row(fx, AGENT_ID, 'idle', { run: '' });
  fx.rows = [agent];
  await openApp(page, detailHash('', 'timeline'));
  await textUntil(page, '#detail-header .header-title', `[7] ${agent.title}`, 'direct narrow runless detail');
  await idle(page);
  check(!await exists(page, '.list-page') && await fetchCount(page, '/api/agents') === 1, 'direct entry did not use one Agents read');
  await page.setViewportSize({ width: 1024, height: 720 });
  await expectSelection(page, agent, 'timeline');

  const spinner = '#timeline .timeline-spinner';
  await holdResponse(page, '/api/agents');
  await domClick(page, '#list-refresh');
  await waitForHeldResponse(page);
  const beforePrompt = await fetchCount(page, '/api/agents');
  await page.locator('#composer-input').fill('Run the focused tests');
  await page.click('#composer-send');
  await until('prompt confirmed', async () => await valueOf(page, '#composer-input') === '');
  await nextFrame(page);
  check(await fetchCount(page, '/api/agents') === beforePrompt, 'prompt confirmation started a duplicate Agents read');
  await releaseResponse(page);
  await idle(page);
  check(await exists(page, spinner), 'read started before confirmation acknowledged the prompt');
  await fixturePoll(page, fx, '/api/agents');
  check(!await exists(page, spinner), 'post-confirmation read did not acknowledge the prompt');

  await pauseClock(context, page);
  fx.fail.set('/api/agents', { mode: 'reply', times: 1, status: 503, headers: { 'retry-after': '7' },
    body: { error: { code: 'busy', message: 'Host busy' } } });
  await domClick(page, '#list-refresh');
  const retry = '#banner-offline button';
  await textUntil(page, '#banner-offline', 'Retrying in 7s', 'detail shares Retry-After');
  await textUntil(page, '#list-offline', 'Retrying in 7s', 'list shares Retry-After');
  const beforeRetry = await fetchCount(page, '/api/agents');
  await page.setViewportSize({ width: 390, height: 640 });
  await until('list hidden while runless detail remains', async () => !await exists(page, '.list-page'));
  await domClick(page, retry);
  await context.clock.runFor(6500);
  await page.setViewportSize({ width: 1024, height: 720 });
  await textUntil(page, '#list-offline', 'Retrying in 1s', 'deadline survives resizing');
  await domClick(page, '#list-refresh');
  await domClick(page, retry);
  check(await fetchCount(page, '/api/agents') === beforeRetry, 'refresh or resizing bypassed Retry-After');

  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  await context.clock.runFor(600);
  await until('retry starts at the shared deadline', () => fx.held.length === 1);
  await domClick(page, '#list-refresh');
  await domClick(page, retry);
  check(await fetchCount(page, '/api/agents') === beforeRetry + 1, 'both panes started duplicate Agents reads');
  fx.rows = [{ ...agent, run: 'run-7' }];
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  await context.clock.resume();
  await textUntil(page, '#timeline', 'Message 45', 'promoted runless detail loads its recorded timeline');
  check(hashOf(page) === detailHash() && !await exists(page, '#list-offline, #banner-offline'),
    'promotion lost the tab or retained stale feedback');

  await pauseClock(context, page);
  fx.fail.set('/api/agents', { mode: 'reply', times: 1, status: 429, headers: { 'retry-after': '7' },
    body: { error: { code: 'busy' } } });
  await domClick(page, '#list-refresh');
  await textUntil(page, '#list-offline', 'Retrying in 7s', 'recorded run list retry');
  const beforeResize = await fetchCount(page, '/api/agents');
  await page.setViewportSize({ width: 390, height: 640 });
  await until('recorded run hides list', async () => !await exists(page, '.list-page'));
  await context.clock.runFor(6500);
  await page.setViewportSize({ width: 1024, height: 720 });
  await textUntil(page, '#list-offline', 'Retrying in 1s', 'paused Agents retained deadline');
  check(await exists(page, selectedCard) && await fetchCount(page, '/api/agents') === beforeResize,
    'recorded run resize discarded the list or restarted the request');
  await context.clock.runFor(600);
  await until('recorded run retries at deadline', async () => await fetchCount(page, '/api/agents') === beforeResize + 1);

}

async function desktopSplitMove(open) {
  for (const order of ['move-first', 'list-first', 'navigate']) {
    const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
    await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
    const agent = row(fx, AGENT_ID, 'busy');
    const neighbor = row(fx, 'live:dev:8', 'busy');
    const destination = row(fx, 'live:dev:9', 'busy', { tab_group: { id: 4, name: 'Review' } });
    fx.rows = [agent, neighbor, destination];
    await openList(page);
    await expectSelection(page, agent, 'timeline');
    const source = groupRoute('browser-check', 0);
    await page.click('#toolbar-move');
    const move = page.locator('#sheet-move');
    const submit = move.getByRole('button', { name: 'Move agent', exact: true });
    await move.getByLabel('Group', { exact: true }).selectOption('4');
    await move.getByLabel('Tab', { exact: true }).selectOption('other');
    if (order === 'move-first') {
      fx.fail.set('/api/agent/move', { mode: 'reply', times: 1, status: 409,
        body: { error: { code: 'unavailable', message: 'Destination unavailable' } } });
      await submit.click();
      await textUntil(page, '#sheet-move [role="alert"]', 'Destination unavailable', 'move failed');
      check(hashOf(page) === source, 'failed Move changed the group URL');
      await expectSelection(page, agent, 'timeline');
      await holdResponse(page, '/api/agents');
      await submit.click();
      await waitForHeldResponse(page);
      await until('Move promotes the preview while Agents is held', () => hashOf(page) === detailHash());
      await expectSelection(page, agent, 'timeline');
      await textUntil(page, '#agent-group-title', 'Default', 'source group before response delivery');
      await releaseResponse(page);
      await textUntil(page, '#agent-group-title', 'Review', 'moved agent follows into the destination group');
      await expectSelection(page, agent, 'timeline');
      await page.goBack();
      await until('Back returns to the source group', () => hashOf(page) === source);
      await expectSelection(page, neighbor, 'timeline');
    } else {
      await holdResponse(page, '/api/agent/move');
      await submit.click();
      await waitForHeldResponse(page);
      if (order === 'list-first') {
        await domClick(page, '#list-refresh');
        await expectSelection(page, neighbor, 'timeline');
        await releaseResponse(page);
        await until('Move follows its unmounted preview', () => hashOf(page) === detailHash());
        await expectSelection(page, agent, 'timeline');
        continue;
      }
      const laterEntry = detailHash(agent.run, 'details', agent.id);
      await page.evaluate((hash) => { location.hash = hash; }, laterEntry);
      await expectWideDetails(page, agent);
      await releaseResponse(page);
      await textUntil(page, '#toast', 'Agent moved.', 'late Move completed');
      check(hashOf(page) === laterEntry, 'late Move changed the active history entry for the same agent');
      await expectWideDetails(page, agent);
    }
  }
}

async function desktopSplitLandscapeHeader(open) {
  const { page, fx } = await open({ viewport: { width: 844, height: 390 } });
  await useSlowPolling(page);
  await page.addInitScript(() => {
    document.addEventListener('DOMContentLoaded', () => {
      document.documentElement.style.setProperty('--safe-left', '47px');
      document.documentElement.style.setProperty('--safe-right', '47px');
    });
  });
  fx.rows = [
    row(fx, AGENT_ID, 'waiting'),
    ...Array.from({ length: 8 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle')),
    row(fx, 'live:dev:9', 'idle', { tab_group: { id: 4, name: 'Review' } }),
  ];
  await openList(page);
  const controls = ['#list-next-waiting', '#start-agent', '#switch-group', '#list-refresh', '#menu-button'];
  await page.locator('.list-page').evaluate((el) => { el.scrollTop = 320; });
  await until('wrapped header clears the sticky heading', () => page.evaluate((selectors) => {
    const header = document.querySelector('#list-header').getBoundingClientRect();
    const list = document.querySelector('.list-page');
    const heading = document.querySelector('#agent-group-title').getBoundingClientRect();
    const rects = selectors.map((selector) => document.querySelector(selector).getBoundingClientRect());
    return list.scrollTop > 0 && header.height >= 88 && Math.abs(heading.top - header.bottom) < 2
      && rects.every((r) => r.left >= 47 && r.right <= list.clientWidth && r.bottom <= heading.top + 1
        && r.width >= 44 && r.height >= 44);
  }, controls));
  for (const [button, sheet] of [['#start-agent', '#sheet-start'], ['#switch-group', '#sheet-groups'], ['#menu-button', '#sheet-menu']]) {
    await page.click(button);
    await page.locator(sheet).locator('.sheet-close').click();
  }
  await idle(page);
  const reads = fx.count('/api/agents');
  await page.click('#list-refresh');
  await until('landscape Refresh starts a read', () => fx.count('/api/agents') > reads);
  await page.click('#list-next-waiting');
  check(await page.locator(cardSelector(AGENT_ID) + ' .agent-open-area').evaluate((el) => el === document.activeElement),
    'landscape waiting shortcut did not focus the card');
}

async function desktopSplitClose(open) {
  for (const withDefaultGroup of [false, true]) {
    const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
    await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
    const agent = row(fx, AGENT_ID, 'busy', { tab_group: { id: 4, name: 'Review' } });
    const other = row(fx, 'live:dev:9', 'busy');
    fx.rows = withDefaultGroup ? [agent, other] : [agent];
    await openList(page);
    await switchGroup(page, 'browser-check', 4);
    await expectSelection(page, agent, 'timeline');
    await page.click('#toolbar-close');
    await idle(page);
    await holdResponse(page, '/api/agents');
    await page.locator('#sheet-close-agent').getByRole('button', { name: 'Close agent', exact: true }).click();
    await waitForHeldResponse(page);
    check(!await exists(page, '#sheet-close-agent'), 'close confirmation survived a successful close');
    await releaseResponse(page);
    if (withDefaultGroup) {
      await expectSelection(page, other, 'timeline');
      check(hashOf(page) === groupRoute('browser-check', 0), 'closing the last agent did not select the default group');
    } else {
      await textUntil(page, '#list-empty', 'No agents are running.', 'closing the last agent shows the empty list');
      check(!await exists(page, '.detail-page'), 'closed agent remained in the preview');
    }
    check(fx.count('/api/agent/close') === 1, 'close was resent');
  }
}

async function desktopSplitCloseGroup(open) {
  for (const back of [false, true]) {
    const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
    await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
    const review = { tab_group: { id: 4, name: 'Review' } };
    const agent = row(fx, AGENT_ID, 'busy', review);
    const neighbor = row(fx, 'live:dev:8', 'busy', review);
    fx.rows = [agent, neighbor, row(fx, 'live:dev:9', 'busy')];
    await openList(page);
    await switchGroup(page, 'browser-check', 4);
    await page.locator(cardSelector(agent.id) + ' .agent-open-area').click();
    await page.click('#toolbar-close');
    if (back) {
      await holdResponse(page, '/api/agent/close');
    } else {
      // Deliver a pre-close snapshot after Close, then fail the first fresh read.
      await holdResponse(page, '/api/agents');
      await domClick(page, '#list-refresh');
      await waitForHeldResponse(page);
      fx.fail.set('/api/agents', { mode: 'reply', times: 1, status: 503, body: {} });
    }
    await page.locator('#sheet-close-agent').getByRole('button', { name: 'Close agent', exact: true }).click();
    if (back) {
      await waitForHeldResponse(page);
      await page.goBack();
      await until('Back to Review', () => hashOf(page) === groupRoute('browser-check', 4));
    } else {
      await until('Close returns home', () => hashOf(page) === '#/');
    }
    await releaseResponse(page);
    if (!back) {
      await page.locator('#list-offline').waitFor();
      check(hashOf(page) === '#/', 'failed refresh chose a stale group');
      await page.click('#list-refresh');
    }
    await expectSelection(page, neighbor, 'timeline');
    check(hashOf(page) === groupRoute('browser-check', 4), 'Close selected the wrong group');
    check(!await exists(page, cardSelector(agent.id)), 'closed agent stayed in the group');
    if (back) {
      await page.goForward();
      await until('closed detail still in forward history', () => hashOf(page) === detailHash());
    }
  }
}

async function narrowCloseWithPendingList(open) {
  const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  const review = { tab_group: { id: 4, name: 'Review' } };
  const agent = row(fx, AGENT_ID, 'busy', review);
  const neighbor = row(fx, 'live:dev:8', 'busy', review);
  fx.rows = [agent, neighbor, row(fx, 'live:dev:9', 'busy')];
  await openList(page);
  await switchGroup(page, 'browser-check', 4);
  await page.locator(cardSelector(agent.id) + ' .agent-open-area').click();
  await idle(page);
  await holdResponse(page, '/api/agents');
  await domClick(page, '#list-refresh');
  await waitForHeldResponse(page);
  await page.setViewportSize({ width: 390, height: 640 });
  await until('list hidden before Close', async () => !await exists(page, '.list-page'));
  await page.click('#overflow-button');
  await page.click('#action-close');
  await page.locator('#sheet-close-agent').getByRole('button', { name: 'Close agent', exact: true }).click();
  await until('Close returns to phone list', async () => hashOf(page) === '#/' && await exists(page, '.list-page'));
  await releaseResponse(page);
  await page.locator(cardSelector(neighbor.id)).waitFor();
  check(hashOf(page) === groupRoute('browser-check', 4), 'Close changed the group on a phone');
  check(!await exists(page, cardSelector(agent.id)), 'pre-close read restored the closed card');
}

async function narrowCloseFromDirectLink(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 640 } });
  fx.legacyClose = true;
  const review = { id: 4, name: 'Review' };
  fx.live.location = { group: review, tab: { id: 5, name: 'Shell' } };
  const agent = row(fx, AGENT_ID, 'busy', { tab_group: review });
  const neighbor = row(fx, 'live:dev:8', 'busy', { tab_group: review });
  fx.rows = [agent, neighbor, row(fx, 'live:dev:9', 'busy')];
  await openApp(page, detailHash());
  await page.click('#overflow-button');
  await page.click('#action-close');
  check(fx.count('/api/agents') === 0, 'direct detail link already loaded the list');
  await page.locator('#sheet-close-agent').getByRole('button', { name: 'Close agent', exact: true }).click();
  await page.locator(cardSelector(neighbor.id)).waitFor();
  check(hashOf(page) === groupRoute('browser-check', 4), 'Close lost the group from the direct detail link');
  check(!await exists(page, cardSelector(agent.id)), 'closed agent appeared in the first list read');
}

async function narrowCloseAfterMove(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 640 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  fx.live.location = { group: { id: 0, name: 'Default' }, tab: { id: 1, name: 'Shell' } };
  const agent = row(fx, AGENT_ID, 'busy');
  const sourceNeighbor = row(fx, 'live:dev:8', 'busy');
  const destinationNeighbor = row(fx, 'live:dev:9', 'busy', { tab_group: { id: 4, name: 'Review' } });
  fx.rows = [agent, sourceNeighbor, destinationNeighbor];
  await openList(page);
  await page.locator(cardSelector(agent.id) + ' .agent-open-area').click();
  await until('agent detail hides the phone list', async () => hashOf(page) === detailHash() && !await exists(page, '.list-page'));
  const listReads = fx.count('/api/agents');
  await page.click('#overflow-button');
  await page.click('#action-move');
  const move = page.locator('#sheet-move');
  await move.getByLabel('Group', { exact: true }).selectOption('4');
  await move.getByLabel('Tab', { exact: true }).selectOption('other');
  await idle(page);
  await holdResponse(page, '/api/history');
  await move.getByRole('button', { name: 'Move agent', exact: true }).click();
  await waitForHeldResponse(page);
  await until('move form closed', async () => !await exists(page, '#sheet-move'));

  await page.click('#overflow-button');
  await page.click('#action-close');
  await textUntil(page, '#sheet-close-agent', 'Default (#0)', 'close opens while the detail still shows the source group');
  check(fx.count('/api/agents') === listReads, 'Agents refreshed while the phone was on detail');
  await page.locator('#sheet-close-agent').getByRole('button', { name: 'Close agent', exact: true }).click();
  await until('Close returns to an Agents group', () => hashOf(page).startsWith('#/g/'));
  check(hashOf(page) === groupRoute('browser-check', 4), 'Close after Move returned to the wrong group');
  await page.locator(cardSelector(destinationNeighbor.id)).waitFor();
  check(!await exists(page, cardSelector(agent.id)), 'closed agent stayed in the destination group');
  await releaseResponse(page);
}

async function narrowCloseWithPendingDestination(open, reload) {
  const { page, fx } = await open({ viewport: { width: 390, height: 640 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  const group = reload ? null : { id: 4, name: 'Review' };
  const groupId = group?.id ?? null;
  fx.live.location = { group: group ?? { id: 0, name: 'Default' }, tab: { id: 5, name: 'Shell' } };
  const agent = row(fx, AGENT_ID, 'busy', { tab_group: group });
  const neighbor = row(fx, 'live:dev:8', 'busy', { tab_group: group });
  fx.rows = [agent, neighbor, row(fx, 'live:dev:9', 'busy')];
  await openList(page);
  await switchGroup(page, 'browser-check', groupId);
  await page.locator(cardSelector(agent.id) + ' .agent-open-area').click();
  await page.click('#overflow-button');
  await page.click('#action-close');
  await holdResponse(page, '/api/agents');
  await page.locator('#sheet-close-agent').getByRole('button', { name: 'Close agent', exact: true }).click();
  await waitForHeldResponse(page);
  check(hashOf(page) === '#/', 'Close resolved before the first fresh Agents response');

  if (reload) {
    await page.reload();
  } else {
    await page.goBack();
    await until('Back restores Review', () => hashOf(page) === groupRoute('browser-check', groupId));
    await page.locator(cardSelector(agent.id)).waitFor();
    await page.goForward();
    await page.locator('.list-main').getByText('Loading agents…', { exact: true }).waitFor();
    check(hashOf(page) === '#/', 'Forward resolved using the pre-close Agents response');
    check(!await exists(page, cardSelector(agent.id)), 'Forward restored the closed agent');
    await releaseResponse(page);
  }
  await page.locator(cardSelector(neighbor.id)).waitFor();
  check(hashOf(page) === groupRoute('browser-check', groupId), 'Close lost the pending group destination');
  check(!await exists(page, cardSelector(agent.id)), 'closed agent appeared after the pending destination resolved');
}

async function desktopSplitLatest(open) {
  const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  const agent = row(fx, AGENT_ID, 'busy');
  fx.rows = [agent];
  await openList(page);
  await expectSelection(page, agent, 'timeline');
  const group = hashOf(page);
  const entry = await page.evaluate(() => history.state.yinzIndex);
  // The wide layout has no Details tab: a tab=details entry opens the drawer.
  await page.evaluate((hash) => { location.hash = hash; }, detailHash('run-7', 'details'));
  await expectWideDetails(page, agent);
  await textUntil(page, '#details', 'run-7', 'preview promoted to Details');
  await page.click('#details-previous');
  await expectSelection(page, agent, 'timeline');
  await page.goBack();
  await expectWideDetails(page, agent);
  await page.goForward();
  await expectSelection(page, agent, 'timeline');
  await page.goBack();
  await expectWideDetails(page, agent);
  await idle(page);
  await holdResponse(page, '/api/history');
  await page.click('#details-latest');
  await waitForHeldResponse(page);
  await page.goBack();
  await expectSelection(page, agent, 'timeline');
  await releaseResponse(page);
  check(hashOf(page) === group && await page.evaluate(() => history.state.yinzIndex) === entry,
    'late Latest response replaced the group entry');
  await page.goForward();
  await expectWideDetails(page, agent);
  await holdResponse(page, '/api/history');
  await page.click('#details-latest');
  await waitForHeldResponse(page);
  // A tab change replaces the entry before the late reply arrives.
  await setInspector(page, false);
  await page.click('#tab-term');
  await releaseResponse(page);
  await idle(page);
  await expectSelection(page, agent, 'term');
  check(hashOf(page) === detailHash('run-7', 'term'), 'late Latest response replaced the chosen tab');
  await setInspector(page, true);
  await page.click('#details-latest');
  await expectSelection(page, agent, 'timeline');
  check(hashOf(page) === detailHash(), 'Latest did not open the explicit Timeline');
}

async function desktopSplitControls(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 720 } });
  const first = row(fx, 'live:dev:8', 'idle');
  const filler = Array.from({ length: 14 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle'));
  const waiting = row(fx, AGENT_ID, 'waiting');
  fx.rows = [first, ...filler, waiting];
  await openList(page);
  await expectSelection(page, first, 'timeline');
  await page.click('#list-next-waiting');
  const card = page.locator(`${cardSelector(waiting.id)} .agent-open-area`);
  check(await card.evaluate((el) => {
    const rect = el.getBoundingClientRect();
    const pane = document.querySelector('.list-page');
    const bottom = pane.getBoundingClientRect().top + pane.clientTop + pane.clientHeight;
    return document.activeElement === el && rect.top >= document.querySelector('.section-title').getBoundingClientRect().bottom - 1
      && rect.bottom <= bottom + 1;
  }), 'Next waiting agent did not reveal and focus the card in the list');
  const offset = await page.locator('.list-page').evaluate((el) => { window.testListNode = el; return el.scrollTop; });
  check(offset > 0, 'waiting card did not require a list scroll');
  async function listStayed() {
    check(await page.evaluate((offset) => {
      const list = document.querySelector('.list-page');
      return list === window.testListNode && Math.abs(list.scrollTop - offset) <= 1 && window.scrollY === 0;
    }, offset), 'detail navigation or interaction moved or remounted the list');
  }
  await page.keyboard.press('Enter');
  await expectSelection(page, waiting, 'term');
  await terminalFits(page);
  await listStayed();
  await page.locator('.xterm-screen').click();
  await page.keyboard.type('hi');
  await until('input delivered to the displayed terminal', () => {
    const writes = fx.bodies('/api/agent/term/input');
    return writes.every((body) => body.agent.id === waiting.id) &&
      Buffer.concat(writes.map((body) => Buffer.from(body.data, 'base64'))).toString() === 'hi';
  });
  await page.click('#tab-timeline');
  await textUntil(page, '#timeline', 'Message 45', 'live timeline in split');
  const timeline = page.locator('#timeline');
  const bottom = await timeline.evaluate((el) => el.scrollTop);
  await timeline.evaluate((el) => { el.scrollTop = 0; });
  check(bottom > 0 && await timeline.evaluate((el) => el.scrollTop) === 0, 'timeline did not scroll separately');
  await listStayed();
  // At 1280px the inspector column is open beside the list and the center.
  await expectInspector(page, true);
  await textUntil(page, '#details', 'run-7', 'details remain usable beside the list');
  await listStayed();
  await page.click('#tab-term');
  await page.setViewportSize({ width: 1100, height: 480 });
  // 1100-1279px defaults to a closed inspector; open it for the narrowest center.
  await expectInspector(page, false);
  await setInspector(page, true);
  await terminalFits(page);
  check(await page.locator('.detail-page').evaluate((pane) => {
    const bar = document.getElementById('workbench-bar').getBoundingClientRect();
    const body = pane.getBoundingClientRect();
    const term = pane.querySelector('.term-stage');
    const keys = pane.querySelector('.screen-keys button');
    const composer = pane.querySelector('#composer-input');
    return bar.bottom === body.top && body.bottom === innerHeight && scrollY === 0 &&
      term.clientHeight > 0 && keys.clientHeight >= 40 && composer.clientHeight > 0 &&
      composer.getBoundingClientRect().bottom <= body.top + pane.scrollHeight;
  }), 'short workbench lost access to Term or the composer');
  await headerClear(page, 'short workbench Term with the inspector');
  await termAllKeysFits(page, '1100x480 with the list and the inspector column');
  await page.locator('#composer-input').scrollIntoViewIfNeeded();
  check(await page.locator('#composer-input').evaluate((input) => {
    const composer = input.getBoundingClientRect();
    return composer.top >= 40 && composer.bottom <= innerHeight + 1 && scrollY === 0 &&
      document.getElementById('workbench-bar').getBoundingClientRect().top === 0;
  }), 'scrolling to the short pane composer hid it or moved the command bar');
  await setInspector(page, false);
  await terminalFits(page);
  const before = await page.locator('.term-stage').boundingBox();
  await page.setViewportSize({ width: 980, height: 700 });
  await terminalFits(page);
  check((await page.locator('.term-stage').boundingBox()).width < before.width, 'terminal did not resize with the pane');
  await noHorizontalOverflow(page, 'resized split terminal');
}

async function groupedAgentList(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const name = 'Release Review 7';
  const longName = `Peer ${XSS(3)} ${'release'.repeat(40)}`;
  const first = row(fx, AGENT_ID, 'waiting', { tab_group: { id: 0, name } });
  const busy = row(fx, 'live:dev:8', 'busy', {
    tab_group: { id: 0, name }, status: 'Checking the build', wrapper: true,
  });
  const second = row(fx, 'live:dev:9', 'idle', { tab_group: { id: 1, name } });
  const secondBusy = row(fx, 'live:dev:15', 'busy', { tab_group: { id: 1, name } });
  const peer = row(fx, 'live:peer:7', 'idle', {
    session: 'peer', current_session: false, tab_group: { id: 0, name },
  });
  const peerLong = row(fx, 'live:peer:8', 'idle', {
    session: 'peer', current_session: false, tab_group: { id: 0xffffffff, name: longName },
  });
  const missing = row(fx, 'live:dev:10', 'idle', { tab_group: null });
  const invalid = row(fx, 'live:dev:11', 'idle', { tab_group: { id: 0x100000000, name: 'Invalid' } });
  const fallbackName = row(fx, 'live:dev:16', 'idle', { tab_group: { id: 3, name: 'Tab group unavailable' } });
  const peerMissing = row(fx, 'live:peer:10', 'idle', {
    session: 'peer', tab_group_session: ' ', current_session: false, tab_group: undefined,
  });
  const ownerless = row(fx, 'live:unknown:12', 'idle', { session: undefined, tab_group: { id: 0, name } });
  const alsoOwnerless = row(fx, 'live:unknown:13', 'idle', { session: ' ', tab_group: { id: 0, name } });
  const unavailable = row(fx, 'live:unavailable:12', 'idle', { session: 'unavailable', current_session: false, tab_group: null });
  const alsoUnavailable = row(fx, 'live:unavailable:13', 'idle', { session: 'unavailable', current_session: false, tab_group: null });
  const unnamed = row(fx, 'live:dev:14', 'idle', { tab_group: { id: 2, name: ' ' } });
  second.html = second.html.replace(' data-redundant-state="idle"', '').replace('>idle</span>', '>Awaiting a deploy</span>');
  fx.rows = [peer, first, second, busy, secondBusy, peerLong, missing, fallbackName, peerMissing,
    ownerless, invalid, alsoOwnerless, unnamed, unavailable, alsoUnavailable];
  fx.counts = { waiting: 4, busy: 2, idle: 10 };
  await openList(page);
  const home = groupRoute('browser-check', 0);
  check(hashOf(page) === home, 'Agents home did not choose the serving session default');
  const sections = () => page.locator('.agent-section').evaluateAll((nodes) => nodes.map((node) => {
    const heading = document.getElementById(node.getAttribute('aria-labelledby'));
    if (!heading || heading !== node.querySelector('h2')) throw new Error('invalid group heading association');
    return [
      heading.querySelector('.section-name').textContent,
      heading.querySelector('.section-session').textContent,
      [...node.querySelectorAll('.agent-card')].map((card) => card.dataset.agentId),
    ];
  }));
  const pages = [
    [['peer', 0], [name, 'Session peer', [peer.id]]],
    [['browser-check', 0], [name, 'Session browser-check · Group 0', [first.id, busy.id]]],
    [['browser-check', 1], [name, 'Session browser-check · Group 1', [second.id, secondBusy.id]]],
    [['peer', 0xffffffff], [longName, 'Session peer', [peerLong.id]]],
    [['browser-check', null], ['Tab group unavailable', 'Session browser-check', [missing.id, invalid.id]]],
    [['browser-check', 3], ['Tab group unavailable', 'Session browser-check · Group 3', [fallbackName.id]]],
    [['peer', null], ['Tab group unavailable', 'Session peer', [peerMissing.id]]],
    [[null, null], ['Tab group unavailable', 'Owning session unknown', [ownerless.id, alsoOwnerless.id]]],
    [['browser-check', 2], ['Unnamed tab group', 'Session browser-check', [unnamed.id]]],
    [['unavailable', null], ['Tab group unavailable', 'Session unavailable', [unavailable.id, alsoUnavailable.id]]],
  ];
  await page.focus('#switch-group');
  await page.keyboard.press('Enter');
  await sheetReady(page, 'sheet-groups', 'group picker holds focus');
  const links = page.locator('#sheet-groups .group-link');
  const hashes = await links.evaluateAll((nodes) => nodes.map((link) => link.hash));
  check(JSON.stringify(hashes) === JSON.stringify(pages.map(([key]) => groupRoute(...key))), 'picker order or group identities are incorrect');
  check(await page.locator('#sheet-groups [aria-current="page"]').getAttribute('href') === home, 'picker omitted current page');
  await noHorizontalOverflow(page, 'group picker at 320px');
  await touchTargets(page, 'group picker at 320px');
  await page.keyboard.press('Escape');
  await until('picker closes and restores focus', async () => await activeId(page) === 'switch-group');
  check(await page.locator(`${cardSelector(busy.id)} .agent-status`).isVisible(), 'hook-supplied status hidden');
  for (const [key, expected] of pages) {
    await switchGroup(page, ...key);
    check(JSON.stringify(await sections()) === JSON.stringify([expected]), 'incorrect group page membership');
    const [title, owner, rows] = expected;
    const label = `${title} · ${rows.length} ${rows.length === 1 ? 'agent' : 'agents'} ${owner}`;
    check(await page.getByRole('heading', { name: label, exact: true }).count() === 1, `wrong accessible heading: ${label}`);
    check(await page.getByRole('region', { name: label, exact: true }).count() === 1, `wrong accessible region: ${label}`);
    await noHorizontalOverflow(page, 'tab group labels at 320px');
  }
  await switchGroup(page, 'browser-check', 0);
  await switchGroup(page, 'browser-check', 1);
  const secondHash = groupRoute('browser-check', 1);
  await page.evaluate(() => history.back());
  await until('Back restores the default group', async () => hashOf(page) === home && await exists(page, cardSelector(first.id)));
  await page.evaluate(() => history.forward());
  await until('Forward restores the second group', async () => hashOf(page) === secondHash && await exists(page, cardSelector(second.id)));
  await page.reload();
  await until('reload restores the second group', async () => hashOf(page) === secondHash && await exists(page, cardSelector(second.id)));
  check(await page.locator('.section-title').first().evaluate((el) => getComputedStyle(el).textTransform) === 'none', 'group name case changed');
  check(await textOf(page, '.need-count') === '4 need you' && (await page.title()).startsWith('(4) '), 'global attention was recomputed from visible rows');
  check(await page.locator(`${cardSelector(second.id)} .agent-status`).isVisible(), 'custom markup status hidden');
  await noInjection(page);

  const renamedGroup = { id: 0, name: 'Review Complete' };
  const local = [first, second, busy, secondBusy];
  fx.rows = [peer, ...local.map((r) => ({ ...r, tab_group: renamedGroup })), peerLong];
  await domClick(page, '#list-refresh');
  await textUntil(page, '#list-empty', 'No agents in this group.', 'selected group disappears');
  check(hashOf(page) === secondHash, 'an empty group redirected');
  const restored = row(fx, 'live:dev:19', 'idle', { tab_group: second.tab_group });
  fx.rows = [...fx.rows, restored];
  await until('selected group recovers', () => exists(page, cardSelector(restored.id)));
  check(hashOf(page) === secondHash, 'group recovery changed the URL');
  const moved = [renamedGroup.name, 'Session browser-check', local.map((r) => r.id)];
  await switchGroup(page, 'browser-check', 0);
  check(JSON.stringify(await sections()) === JSON.stringify([moved]), 'rename or group move did not update the default page');
  check(hashOf(page) === home, 'rename changed the default group URL');
}

async function pinnedGroupHeading(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  for (const name of ['Pinned', `Pinned ${'release'.repeat(12)}`]) {
    const tab_group = { id: 0, name };
    fx.rows = Array.from({ length: 16 }, (_, i) => row(fx, `live:dev:${40 + i}`, 'idle', { tab_group }));
    await openList(page);
    await until(`${name} heading`, async () => await textOf(page, '.section-name') === name);
    await page.evaluate(() => window.scrollTo({ top: document.documentElement.scrollHeight, behavior: 'instant' }));
    const g = await page.evaluate(() => {
      const bar = document.getElementById('list-header').getBoundingClientRect();
      const heading = document.querySelector('.section-title');
      const rect = heading.getBoundingClientRect();
      const hit = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
      return {
        scroll: scrollY, barTop: bar.top, barBottom: bar.bottom, top: rect.top, height: rect.height,
        covers: heading.contains(hit), background: getComputedStyle(heading).backgroundColor,
      };
    });
    check(g.scroll > 0 && Math.abs(g.barTop) <= 1 && Math.abs(g.top - g.barBottom) <= 1 && g.covers,
      `group heading did not stay pinned under the Agents bar: ${JSON.stringify(g)}`);
    check(!/rgba\(.*, 0\)|transparent/.test(g.background), `pinned group heading is transparent: ${g.background}`);
    await noHorizontalOverflow(page, 'pinned group heading at 320px');
  }
}

async function groupHistoryScroll(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const session = 'browser-check';
  const groups = ['First', 'Second', 'Short'].map((name, id) => ({ id, name }));
  const cards = groups.map((tab_group, index) =>
    Array.from({ length: index === 2 ? 1 : 16 }, (_, i) =>
      row(fx, `live:dev:${30 + index * 20 + i}`, 'idle', { tab_group })));
  fx.rows = cards.flat();
  await openList(page);
  // The cards use both Terminess subsets. A subset that swaps in after a scroll
  // shifts the rows (Firefox anchors the offset by a few pixels), so the saved
  // offsets would differ from the requested ones. Measure after both arrive.
  await waitForAppFont(page);
  await waitForAppFont(page, 'U+100-10FFFF');

  function expectOffset(id, top, description) {
    return until(description, async () =>
      hashOf(page) === groupRoute(session, id) &&
      await exists(page, cardSelector(cards[id][0].id)) &&
      await page.evaluate((top) => Math.abs(window.scrollY - top) <= 1, top));
  }
  async function scrollGroup(id, top) {
    await page.evaluate((top) => window.scrollTo({ top, behavior: 'instant' }), top);
    await expectOffset(id, top, 'the fixture scrolls to the requested offset');
  }
  async function traverse(delta, id, top, description) {
    await page.evaluate((delta) => history.go(delta), delta);
    await expectOffset(id, top, description);
  }

  await expectOffset(0, 0, 'Agents opens at the top of the first group');
  await scrollGroup(0, 500);
  await switchGroup(page, session, 1);
  await expectOffset(1, 0, 'a new selection opens at the top of another long group');
  await scrollGroup(1, 1000);
  await switchGroup(page, session, 2);
  await expectOffset(2, 0, 'a new selection opens at the top of a short group');
  await traverse(-1, 1, 1000, 'Back restores the second group from a short page');
  await traverse(-1, 0, 500, 'Back restores the first group');
  await traverse(1, 1, 1000, 'Forward restores the second group');
  await traverse(1, 2, 0, 'Forward restores the short group');

  await switchGroup(page, session, 1);
  await expectOffset(1, 0, 'a new entry for a visited group starts at the top');
  await scrollGroup(1, 650);
  await traverse(-2, 1, 1000, 'a history jump to the same group restores the older entry');
  await traverse(2, 1, 650, 'a history jump forward restores the newer entry');
}

async function groupDialogFocus(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const first = row(fx, AGENT_ID, 'idle', { tab_group: { id: 0, name: 'First' } });
  const second = row(fx, 'live:dev:8', 'idle', { tab_group: { id: 1, name: 'Second' } });
  const third = row(fx, 'live:dev:9', 'idle', { tab_group: { id: 2, name: 'Third' } });
  fx.rows = [first, third, second];
  await openList(page);

  const picker = '#sheet-groups';
  const links = page.locator(`${picker} .group-link`);
  const route = (id) => groupRoute('browser-check', id);
  const groupLink = (id) => page.locator(`${picker} a[href="${route(id)}"]`);
  const isFocused = (control) => control.evaluateAll(([el]) => el === document.activeElement);
  const waitForGroup = (agent) => until(`group ${agent.tab_group.name} is rendered`, async () =>
    hashOf(page) === route(agent.tab_group.id) && await exists(page, cardSelector(agent.id)));

  await page.click('#switch-group');
  check(await links.last().getAttribute('href') === route(1), 'the second group must start last in the picker');
  await groupLink(1).focus();
  fx.rows = [second, first, third];
  await until('the poll moves the focused group to first', async () =>
    await links.first().getAttribute('href') === route(1));
  check(await isFocused(groupLink(1)), 'the poll dropped focus from the reordered group link');
  await page.keyboard.press('Enter');
  await waitForGroup(second);
  check(!(await exists(page, picker)) && await activeId(page) === 'main', 'selecting a group did not close the picker and focus the page');

  await page.focus('#switch-group');
  await page.keyboard.press('Enter');
  await sheetReady(page, 'sheet-groups', 'the picker opens from the keyboard');
  for (const id of [1, 0, 2]) {
    await page.keyboard.press('Tab');
    check(await isFocused(groupLink(id)), 'Tab did not reach the next group link');
  }
  const focusedGeometry = () => groupLink(2).evaluate((link) => {
    const body = link.closest('.sheet-body');
    const rect = link.getBoundingClientRect();
    const top = body.getBoundingClientRect().top + body.clientTop;
    return {
      focused: link === document.activeElement,
      visible: rect.bottom > top && rect.top < top + body.clientHeight,
      sheetTop: body.scrollTop,
      pageTop: window.scrollY,
    };
  });
  const beforeInsertion = await focusedGeometry();
  check(beforeInsertion.focused && beforeInsertion.visible, 'the focused group should start visible');
  const inserted = Array.from({ length: 20 }, (_, i) =>
    row(fx, `live:dev:${30 + i}`, 'idle', { tab_group: { id: 10 + i, name: `Added ${i}` } }));
  fx.rows = [...inserted, second, first, third];
  await until('the poll inserts groups above the focused link', async () => await links.count() === inserted.length + 3);
  const afterInsertion = await focusedGeometry();
  check(afterInsertion.focused && afterInsertion.visible && afterInsertion.sheetTop > 0,
    'the poll clipped the focused group link');
  check(afterInsertion.pageTop === beforeInsertion.pageTop, 'revealing the group link scrolled the page');

  await page.locator(`${picker} .sheet-body`).evaluate((body) => { body.scrollTop = 0; });
  const scrolledAway = await focusedGeometry();
  check(scrolledAway.focused && !scrolledAway.visible && scrolledAway.sheetTop === 0,
    'the picker fixture did not scroll the focused link out of view');
  fx.rows = [...inserted, second, first, { ...third, tab_group: { ...third.tab_group, name: 'Third renamed' } }];
  await textUntil(page, `${picker} a[href="${route(2)}"] .section-name`, 'Third renamed', 'poll renames the hidden group');
  const afterRename = await focusedGeometry();
  check(afterRename.focused && !afterRename.visible && afterRename.sheetTop === 0,
    'the poll undid manual scrolling in the picker');

  fx.rows = [second, first];
  await until('the poll removes the focused group', async () => await links.count() === 2);
  check(await isFocused(page.locator(`${picker} .sheet-close`)), 'the removed group did not return focus to Close');
  await page.keyboard.press('Enter');
  await until('Close dismisses the picker', async () => !(await exists(page, picker)));

  for (const [opener, sheet, selector] of [
    ['#switch-group', picker, `.group-link[href="${route(1)}"]`],
    ['#menu-button', '#sheet-menu', '#logout-all'],
    ['#menu-button', '#sheet-logout-all', '[data-autofocus]'],
  ]) {
    await page.click(opener);
    if (sheet === '#sheet-logout-all') await page.click('#logout-all');
    const control = page.locator(`${sheet} ${selector}`);
    await control.focus();
    await page.evaluate(() => history.back());
    await waitForGroup(first);
    check(await isFocused(control), `Back moved focus out of ${sheet} or off its active control`);
    await page.evaluate(() => history.forward());
    await waitForGroup(second);
    check(await isFocused(control), `Forward moved focus out of ${sheet} or off its active control`);
    await page.keyboard.press('Escape');
    await until(`Escape dismisses ${sheet}`, async () => !(await exists(page, sheet)));
  }

  for (const dismiss of ['Escape', 'Close']) {
    fx.rows = [second, first];
    await until('the other group brings the picker opener back', () => exists(page, '#switch-group'));
    await page.focus('#switch-group');
    await page.keyboard.press('Enter');
    await sheetReady(page, 'sheet-groups', 'the picker opens with both groups');
    fx.rows = [second];
    await until('the poll removes the picker opener', async () =>
      !(await exists(page, '#switch-group')) && await links.count() === 1);
    if (dismiss === 'Escape') await page.keyboard.press('Escape');
    else await page.locator(`${picker} .sheet-close`).click();
    await until(`${dismiss} dismisses the picker and focuses Agents main`, async () =>
      !(await exists(page, picker)) && await activeId(page) === 'main');
  }
}

async function peerGroupOwnership(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const source = row(fx, 'live:old-name:7', 'waiting', {
    title: 'Original peer', session: 'old-name', tab_group_session: 'old-name', current_session: false,
    tab_group: { id: 0, name: 'Source default' }, detail_id: peerSelector('a'),
  });
  const replacement = row(fx, source.id, 'waiting', {
    title: 'Replacement peer', session: 'old-name', tab_group_session: 'old-name', current_session: false,
    tab_group: { id: 0, name: 'Replacement default' }, detail_id: peerSelector('b'),
    ref: { ...source.ref, session_id: 'replacement-conversation' },
  });
  const missing = row(fx, 'live:old-name:8', 'idle', {
    title: 'Original ungrouped', session: 'old-name', tab_group_session: 'old-name', current_session: false,
    tab_group: null,
  });
  const replacementMissing = row(fx, missing.id, 'idle', {
    title: 'Replacement ungrouped', session: 'old-name', tab_group_session: 'old-name', current_session: false,
    tab_group: null, ref: { ...missing.ref, session_id: 'another-conversation' },
  });
  fx.rows = [source, missing];
  await openList(page);

  const region = (group, session) => page.getByRole('region', {
    name: `${group} · 1 agent Session ${session}`, exact: true,
  });
  const oldKey = region('Source default', 'old-name').getByRole('button', { name: 'Key 1', exact: true });
  await oldKey.focus();
  const oldNode = await oldKey.elementHandle();
  const renamed = { ...source, tab_group_session: 'new-name' };
  const renamedMissing = { ...missing, tab_group_session: 'new-name' };
  fx.rows = [renamed, replacement, renamedMissing, replacementMissing];

  const sections = () => page.locator('.agent-section').evaluateAll((nodes) => nodes.map((section) => [
    section.querySelector('.section-name').textContent,
    section.querySelector('.section-session').textContent,
    [...section.querySelectorAll('.agent-card')].map((card) => [
      card.dataset.agentId, card.querySelector('.agent-title').textContent, card.querySelector('.badge-peer').textContent,
    ]),
  ]));
  const expected = [
    ['Source default', 'Session new-name', [[source.id, `[7] ${source.title}`, 'session new-name']]],
    ['Replacement default', 'Session old-name', [[replacement.id, `[7] ${replacement.title}`, 'session old-name']]],
    ['Tab group unavailable', 'Session new-name', [[missing.id, `[8] ${missing.title}`, 'session new-name']]],
    ['Tab group unavailable', 'Session old-name', [[replacementMissing.id, `[8] ${replacementMissing.title}`, 'session old-name']]],
  ];
  await until('the reused name shows its own page', async () => JSON.stringify(await sections()) === JSON.stringify([expected[1]]));
  check(hashOf(page) === groupRoute('old-name', 0), 'peer rename changed the URL of the selected page');
  check(await oldNode.evaluate((el) => !el.isConnected), 'the replacement reused the original quick key');
  check(await page.evaluate(() => document.activeElement === document.body), 'the replacement inherited focus');
  for (const [owner, id, index] of [['new-name', null, 2], ['old-name', null, 3], ['new-name', 0, 0]]) {
    await switchGroup(page, owner, id);
    check(JSON.stringify(await sections()) === JSON.stringify([expected[index]]), 'mixed peer rows across pages');
  }
  const sourceRegion = region('Source default', 'new-name');
  const currentKey = sourceRegion.getByRole('button', { name: 'Key 1', exact: true });
  await currentKey.focus();

  // Enter posts the old guarded identity even though the visible owner is the new name.
  await page.keyboard.press('Enter');
  await until('renamed peer quick key posts', () => fx.count('/api/agent/keys', 'POST') === 1);
  await until('renamed peer quick key completes', () => currentKey.isEnabled());
  check(JSON.stringify(fx.bodies('/api/agent/keys')) === JSON.stringify([{ agent: source.ref, keys: ['1'] }]),
    'Enter changed the guarded ref or sent more than one request');
  for (const status of [409, 200]) {
    const changed = { outcome: 'target_changed', message: 'Agent disappeared or changed identity' };
    fx.fail.set('/api/agent/keys', { mode: 'reply', times: 1, status,
      body: status === 200 ? { response: changed } : { error: { ...changed, code: 'target_changed' } } });
    await currentKey.click();
    await textUntil(page, '#toast', 'Refresh Agents and reopen the card', `HTTP ${status} retry guidance`);
    await until('rejected key is disabled', () => currentKey.isDisabled());
    await sourceRegion.getByRole('link', { name: 'Open', exact: true }).click();
    await until('reopened peer is verified', () => page.locator('#composer-input').isEnabled());
    await page.goBack();
    await until('verified peer key is re-enabled', () => currentKey.isEnabled());
  }
  fx.fail.set('/api/agent/keys', { mode: 'reply', times: 1, status: 200,
    body: { response: { outcome: 'failed', message: 'Agent request outcome unknown; inspect agent before retrying' } } });
  await currentKey.click();
  await textUntil(page, '#toast', 'inspect agent before retrying', 'uncertain key outcome');

  const sourceSection = await sourceRegion.elementHandle();
  const publishedId = 'live:new-name:7';
  const published = { ...renamed, id: publishedId, session: 'new-name' };
  const publishedMissingId = 'live:new-name:8';
  const publishedMissing = {
    ...renamedMissing, id: publishedMissingId, session: 'new-name', ref: { ...renamedMissing.ref, id: publishedMissingId },
  };
  fx.rows = [published, replacement, publishedMissing, replacementMissing];
  await until('poll publishes the renamed checkpoint', () => exists(page, cardSelector(publishedId)));
  check(await sourceSection.evaluate((el, id) => el.isConnected && el.querySelector('.agent-card')?.dataset.agentId === id, publishedId),
    'republishing the checkpoint replaced the section for the same cache owner');
  await currentKey.click();
  await until('published peer key keeps its ref', () => fx.bodies('/api/agent/keys').length === 5);
  check(fx.bodies('/api/agent/keys').at(-1).agent.id === source.detail_id, 'republication changed the guarded ref');
}

function peerDetailRows(fx) {
  const renamed = row(fx, 'live:old-peer:7', 'waiting', {
    title: 'Original peer', session: 'old-peer', tab_group_session: 'new-peer', current_session: false,
    detail_id: peerSelector('a'), run: '', tab_group: { id: 0, name: 'Source' },
  });
  const replacement = row(fx, renamed.id, 'waiting', {
    title: 'Replacement peer', session: 'old-peer', tab_group_session: 'old-peer', current_session: false,
    detail_id: peerSelector('c'), run: '', tab_group: { id: 0, name: 'Replacement' },
  });
  const published = { ...renamed, id: 'live:new-peer:7', session: 'new-peer' };
  return { renamed, replacement, published };
}

const peerRegion = (page, name, owner) => page.getByRole('region', {
  name: `${name} · 1 agent Session ${owner}`, exact: true,
});

async function peerWaitingOrder(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 700 } });
  const { renamed, replacement, published } = peerDetailRows(fx);
  const home = row(fx, 'live:dev:8', 'idle');
  const ago = (minutes) => Date.now() - minutes * 60000;
  const other = row(fx, 'live:dev:9', 'waiting', { tab_group: { id: 1, name: 'Other' }, last_hook_at_ms: ago(30) });
  const original = { ...renamed, tab_group_session: 'old-peer', last_hook_at_ms: ago(60) };
  fx.rows = [home, original, other];
  await openList(page);
  const titles = () => page.locator('.waiting-row-title').allTextContents();
  const first = page.locator('a.waiting-row').first();
  await textUntil(page, '.waiting-row-title', original.title, 'the oldest wait is first');
  await first.focus();

  // The replacement shares the old public ID, but is not waiting.
  const idle = { ...replacement, state: 'idle' };
  const recent = { ...renamed, last_hook_at_ms: ago(5) };
  fx.rows = [home, other, idle, recent];
  await refreshFixture(page, fx, '/api/agents');
  await textUntil(page, '#waiting-elsewhere', 'new-peer', 'the waiting group follows the rename');
  check((await titles())[0].includes(original.title) && await isFocused(first), 'the name collision moved the waiting peer');
  fx.rows = [home, other, idle, { ...published, last_hook_at_ms: ago(4) }];
  await refreshFixture(page, fx, '/api/agents');
  await textUntil(page, '#waiting-elsewhere', '4m', 'the renamed peer publishes its new ID');
  check((await titles())[0].includes(original.title) && await isFocused(first), 'republication moved the waiting peer');

  const detail_id = peerSelector('d');
  const restarted = { ...published, detail_id, ref: { ...published.ref, id: detail_id, session_id: 'conv-2' }, last_hook_at_ms: ago(3) };
  fx.rows = [home, other, { ...replacement, last_hook_at_ms: ago(90) }, restarted];
  await refreshFixture(page, fx, '/api/agents');
  await textUntil(page, '#waiting-elsewhere', replacement.title, 'the replacement starts waiting');
  const order = await titles();
  check(order[0].includes(original.title) && order[1].includes(other.title) && order[2].includes(replacement.title),
    `the new conversation or wait displaced an existing row: ${order}`);
  check(decodeURIComponent(await first.getAttribute('href')).includes(detail_id), 'the waiting row kept the previous conversation');
}

async function endedWaitingOrder(open, { hold, peer }) {
  const { page, fx } = await open({ viewport: { width: 940, height: 720 } });
  const { renamed, replacement } = peerDetailRows(fx);
  const ago = (minutes) => Date.now() - minutes * 60000;
  const home = row(fx, 'live:dev:8', 'idle');
  const other = row(fx, 'live:dev:9', 'waiting', { tab_group: { id: 1, name: 'Other' }, last_hook_at_ms: ago(30) });
  const original = peer ? { ...renamed, tab_group_session: 'old-peer', last_hook_at_ms: ago(60) }
    : row(fx, 'live:dev:7', 'waiting', { tab_group: other.tab_group, last_hook_at_ms: ago(60) });
  const next = { ...(peer ? replacement : original), last_hook_at_ms: ago(1) };
  fx.rows = [home, original, other];
  await openList(page);
  const first = page.locator('.waiting-row').first();
  await textUntil(page, '.waiting-row-title', original.title, 'the oldest wait is first');
  await first.focus();
  if (hold) await first.hover();

  if (peer) {
    fx.rows = [home, other, { ...renamed, state: 'idle' }, next];
  } else {
    fx.rows = [home, other, { ...original, state: 'idle' }];
    await fixturePoll(page, fx, '/api/agents');
    await textUntil(page, '#waiting-elsewhere', 'No longer waiting', 'the first wait ends');
    fx.rows = [home, other, next];
  }
  await fixturePoll(page, fx, '/api/agents');
  if (hold) {
    check(await first.innerText() === 'No longer waiting' && await page.locator('a.waiting-row').count() === 1,
      'a new wait took over the held link');
    await page.mouse.move(850, 400);
  }
  await until('the new wait follows the uninterrupted wait', async () => {
    const titles = await page.locator('.waiting-row-title').allTextContents();
    return titles.length === 2 && titles[0].includes(other.title) && titles[1].includes(next.title);
  });
  check(await activeId(page) === 'main', 'a new wait inherited focus');
  const href = await page.locator('a.waiting-row').last().getAttribute('href');
  check(decodeURIComponent(href).includes(next.ref.id), 'the appended wait links to the wrong agent');
}

async function peerFocusAcrossRepublication(open, control) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const { renamed, replacement, published } = peerDetailRows(fx);
  const key = control.includes('quick-key');
  fx.rows = [renamed];
  await openList(page);
  const original = peerRegion(page, 'Source', 'new-peer').locator(control);
  await original.focus();
  fx.rows = [replacement, published];
  await until('poll republishes original and restores the old name', () =>
    exists(page, cardSelector(published.id)));
  check(await original.evaluate((el) => document.activeElement === el), 'focus left the republished peer');
  await page.keyboard.press('Enter');
  if (key) {
    await until('focused key posts once', () => fx.count('/api/agent/keys', 'POST') === 1);
    check(JSON.stringify(fx.bodies('/api/agent/keys')[0]) === JSON.stringify({ agent: renamed.ref, keys: ['1'] }),
      'the replacement inherited the focused key');
    await until('key re-enabled', () => original.isEnabled());
  } else {
    await textUntil(page, '#detail-header .header-title', `[7] ${renamed.title}`, 'Enter opens the original peer');
    check(decodeURIComponent(await hashOf(page)).startsWith(`#/a/${renamed.detail_id}?`), 'opened the wrong selector');
    await until('Screen uses the scoped ref', () => fx.bodies('/api/agent/term').some((body) => body.agent.id === renamed.detail_id));
    await domClick(page, '#detail-back');
    await until('return to the peer cards', () => original.count());
  }
  await original.focus();
  fx.rows = [replacement];
  await until('original peer disappears', async () => !(await original.count()));
  check(await page.evaluate(() => document.activeElement === document.body), 'replacement inherited focus');
  const beforeEnter = await hashOf(page);
  await page.keyboard.press('Enter');
  check(await hashOf(page) === beforeEnter && fx.count('/api/agent/keys', 'POST') === Number(key),
    'Enter activated a control after the original peer disappeared');
}

async function scopedPeerDetails(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const { renamed, replacement, published } = peerDetailRows(fx);
  fx.rows = [renamed];
  await openList(page);
  const openCard = (name, owner) => peerRegion(page, name, owner).getByRole('link', { name: 'Open', exact: true }).click();
  await openCard('Source', 'new-peer');
  await textUntil(page, '#detail-header .header-title', `[7] ${renamed.title}`, 'runless source title');
  await page.locator('#composer-input').fill('Original attempted prompt');
  fx.fail.set('/api/agent/prompt', { mode: 'abort', times: 1 });
  await page.click('#composer-send');
  await until('lost prompt outcome is visible', () => exists(page, '#submission-unknown'));
  await page.locator('#composer-input').fill('Original edited draft');

  const recorded = { ...published, run: 'run-after-publication' };
  fx.rows = [replacement, recorded];
  await until('runless peer gains a recorded run after republication', async () =>
    decodeURIComponent(await hashOf(page)).includes(`${renamed.detail_id}?run=run-after-publication`));
  await until('same peer keeps its edited draft and pending attempt', async () =>
    (await valueOf(page, '#composer-input')) === 'Original edited draft' && await exists(page, '#submission-retry'));
  await domClick(page, '#detail-back');
  await switchGroup(page, 'old-peer', 0);
  await openCard('Replacement', 'old-peer');
  await textUntil(page, '#detail-header .header-title', replacement.title, 'replacement title');
  // The title comes from the list row. The prompt box waits for the first read.
  await until('replacement prompt box', () => exists(page, '#composer-input'));
  check(await valueOf(page, '#composer-input') === '', 'replacement inherited the original draft');
  check(!(await exists(page, '#submission-retry, .stale-submissions')), 'replacement inherited the original attempt');
  await page.locator('#composer-input').fill('Replacement draft');
  await domClick(page, '#detail-back');
  await switchGroup(page, 'new-peer', 0);
  await openCard('Source', 'new-peer');
  await until('original keeps its draft across navigation', async () =>
    (await valueOf(page, '#composer-input')) === 'Original edited draft' && await exists(page, '#submission-retry'));
  await page.click('#tab-timeline');
  await textUntil(page, '#timeline', 'Stored run-after-publication message', 'original history');
  fx.rows = [replacement, { ...recorded, run: 'next-run' }];
  await until('same peer changes run', async () => (await hashOf(page)).includes('run=next-run'));
  await textUntil(page, '#timeline', 'Stored next-run message', 'rollover history');
  check(fx.log.some((e) => e.path === '/api/usage' && e.query.get('agent') === renamed.detail_id), 'Usage lost the scoped selector');

  await page.click('#overflow-button');
  await sheetReady(page, 'sheet-overflow', 'actions sheet holds focus');
  await page.click('#action-keys');
  await until('keys sheet open', () => exists(page, '#sheet-keys'));
  fx.rows = [replacement];
  await textUntil(page, '#banner-agent-gone', 'history stays readable', 'scoped peer disappears');
  check(!(await exists(page, '#sheet-keys, #composer-input, #submission-retry')), 'missing peer retained live controls');
  await page.reload();
  await until('reloaded route exposes only recovery text', () => exists(page, '.stale-submissions textarea'));
  check(JSON.stringify(await page.locator('.stale-submissions textarea').evaluateAll((nodes) =>
    nodes.map((node) => [node.value, node.readOnly]))) === JSON.stringify([
    ['Original attempted prompt', true], ['Original edited draft', true],
  ]), 'recovery did not isolate both saved texts');
  check(!(await exists(page, '#submission-retry, .submission-adopt')), 'unverified peer offered retry or adoption');
  fx.rows = [replacement, { ...recorded, run: 'next-run' }];
  await until('same peer returns and permits explicit retry', () => exists(page, '#submission-retry'));
  check(fx.count('/api/agent/prompt', 'POST') === 1, 'navigation replayed a prompt');
  await page.click('#submission-retry');
  await until('explicit retry posts', () => fx.count('/api/agent/prompt', 'POST') === 2);
  const [first, retry] = fx.bodies('/api/agent/prompt');
  check(JSON.stringify(first) === JSON.stringify(retry) && first.agent.id === renamed.detail_id,
    'the retry changed the prompt, submission ID or target');
  await until('submitted attempt clears', async () => !(await exists(page, '#submission-retry')));
  check(await valueOf(page, '#composer-input') === 'Original edited draft', 'retry cleared the separately edited draft');
}

async function openScopedPeer(open, { run = 'peer-retained', state = 'busy', viewport = { width: 320, height: 640 } } = {}) {
  const { page, fx } = await open({ viewport });
  const { published, replacement } = peerDetailRows(fx);
  const peer = { ...published, run, state };
  const hash = `#/a/${encodeURIComponent(peer.detail_id)}?${new URLSearchParams({ run, tab: 'timeline' })}`;
  fx.rows = [peer, replacement];
  await openApp(page, hash);
  await until('scoped composer is enabled', () => page.locator('#composer-input').isEnabled());
  return { page, fx, peer, replacement, hash };
}

async function saveUnknownPeerPrompt(page, fx) {
  await page.locator('#composer-input').fill('Original attempted prompt');
  fx.fail.set('/api/agent/prompt', { mode: 'abort', times: 1 });
  await page.click('#composer-send');
  await until('lost prompt outcome is visible', () => exists(page, '#submission-unknown'));
  await page.locator('#composer-input').fill('Independent edited draft');
}

async function assertPeerRecovery(page, texts) {
  const values = () => page.locator('.stale-submissions textarea').evaluateAll((nodes) =>
    nodes.map((node) => [node.value, node.readOnly]));
  const expected = JSON.stringify(texts.map((text) => [text, true]));
  await until('read-only recovery contains the saved texts', async () => JSON.stringify(await values()) === expected);
  check(!(await exists(page, '#composer-input, #overflow-button, #submission-retry, .submission-adopt, .screen-keys')),
    'an unverified peer offered live controls');
  check(await page.locator('#tab-term').isDisabled(), 'an unverified peer allowed Screen');
}

async function useSlowPolling(page, poll = { list_ms: 600000 }) {
  await page.addInitScript((poll) => {
    document.addEventListener('readystatechange', () => {
      const node = document.getElementById('yinz-config');
      if (document.readyState === 'interactive' && node) {
        const config = JSON.parse(node.textContent);
        node.textContent = JSON.stringify({ ...config, poll: { ...config.poll, ...poll } });
      }
    });
  }, poll);
}

async function manageAgent(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const malformed = (path, body) => fx.fail.set(path, { mode: 'reply', status: 200, times: 1, body });
  const retryMalformed = async (sheet, submit) => {
    await until('malformed inventory reported in the open sheet', async () =>
      (await sheet.getByRole('alert').allTextContents()).some((text) => text.includes('response this page cannot read')));
    check(await submit.isDisabled(), 'malformed inventory enabled submission');
    await sheet.getByRole('button', { name: 'Retry', exact: true }).click();
  };
  await useSlowPolling(page);
  fx.rows = [];
  await openApp(page, '#/');
  await textUntil(page, '#list-empty', 'No agents', 'empty list');
  const add = page.locator('#list-header').getByRole('button', { name: 'Start agent', exact: true });
  check(await add.innerText() === '+', 'header launch button must display +');
  await add.click();
  await page.locator('#sheet-start').getByRole('button', { name: 'Cancel' }).click();
  check(await activeId(page) === 'start-agent', 'cancel did not return focus to the header');
  malformed('/api/agent/launch-choices', {});
  await page.click('#start-agent');
  const start = page.locator('#sheet-start');
  const submitStart = start.getByRole('button', { name: 'Start agent', exact: true });
  await retryMalformed(start, submitStart);
  await start.getByLabel('Provider').selectOption('codex');
  malformed('/api/agent/launch-choices', { server_instance: 'browser-instance', session: 'browser-check', providers: ['bad provider'],
    projects: ['Review'], worktrees: [{ path: '/review', branch: 7 }] });
  await start.getByLabel('Project').selectOption('Review');
  await retryMalformed(start, submitStart);
  check(await start.getByLabel('Provider').inputValue() === 'codex', 'invalid choices replaced the selected provider');
  await start.getByLabel('Worktree').selectOption({ label: 'Detached HEAD · /review' });
  fx.fail.set('/api/agent/launch', { mode: 'abort', times: 1 });
  await submitStart.click();
  await textUntil(page, '#sheet-start [role=alert]', 'Cannot reach', 'uncertain launch');
  const key = 'yinz.web.v1.pending-launch';
  const savedLaunch = () => page.evaluate((k) => {
    const saved = JSON.parse(sessionStorage.getItem(k));
    return saved?.body ?? saved;
  }, key);
  const saved = await savedLaunch();
  check(!Object.hasOwn(saved, 'group'), 'empty list supplied a launch group');
  await page.evaluate(([key, body]) => sessionStorage.setItem(key, JSON.stringify(body)), [key, saved]);
  fx.launchInstance = 'browser-instance-new';
  await page.reload();
  await page.click('#start-agent');
  const checkLaunch = start.getByRole('button', { name: 'Check launch' });
  const forget = start.getByRole('button', { name: 'Forget launch' });
  fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
  await checkLaunch.click();
  await until('launch check in flight', () => fx.held.length === 1);
  check(await forget.isDisabled(), 'could forget a launch during a check');
  fx.releaseHeld();
  await textUntil(page, '#sheet-start [role=alert]', 'Cannot reach', 'interrupted check');
  await checkLaunch.click();
  await textUntil(page, '#sheet-start [role=alert]', 'unknown after restart', 'retired launch');
  const attempts = fx.bodies('/api/agent/launch');
  check(attempts.length === 3 && attempts.every((body) => JSON.stringify(body) === JSON.stringify(saved)),
    'checking a retired launch changed the saved submission');
  const posts = () => fx.log.filter((r) => r.method === 'POST').length;
  const beforeForget = posts();
  const confirmation = page.getByRole('dialog', { name: 'Forget launch?' });
  await forget.click();
  await confirmation.getByText('The original agent may already be running. Starting again could create a second agent.', { exact: true }).waitFor();
  await confirmation.getByRole('button', { name: 'Cancel' }).click();
  await checkLaunch.waitFor();
  await page.reload();
  await page.click('#start-agent');
  check(JSON.stringify(await savedLaunch()) === JSON.stringify(saved), 'cancelling lost the saved launch');
  // Make the first removal fail while keeping storage readable.
  await page.evaluate((key) => {
    const remove = Storage.prototype.removeItem;
    Storage.prototype.removeItem = function (item) {
      if (this === sessionStorage && item === key) {
        Storage.prototype.removeItem = remove;
        throw new DOMException('Storage denied', 'SecurityError');
      }
      return remove.call(this, item);
    };
  }, key);
  await forget.click();
  await confirmation.getByRole('button', { name: 'Forget launch' }).click();
  await textUntil(page, '#sheet-start [role=alert]', 'Could not remove', 'failed forget keeps recovery available');
  check(await checkLaunch.isEnabled() && (await savedLaunch()).submission_id === saved.submission_id, 'failed removal lost recovery');
  const choicesBefore = fx.count('/api/agent/launch-choices', 'GET');
  await forget.click();
  await confirmation.getByRole('button', { name: 'Forget launch' }).click();
  await until('forgotten launch gives way to refreshed choices', async () =>
    fx.count('/api/agent/launch-choices', 'GET') > choicesBefore && await start.getByLabel('Provider').isVisible());
  check(await savedLaunch() === null && posts() === beforeForget, 'forgetting must only clear local storage');
  await start.getByLabel('Provider').selectOption('codex');
  await start.getByLabel('Project').selectOption('Review');
  await start.getByLabel('Worktree').selectOption({ label: 'Detached HEAD · /review' });
  fx.fail.set('/api/agent/launch', { mode: 'abort', times: 1 });
  await submitStart.click();
  await textUntil(page, '#sheet-start [role=alert]', 'Cannot reach', 'fresh launch needs recovery');
  const fresh = await savedLaunch();
  check(fresh.submission_id.startsWith(fx.launchInstance + '.') && fresh.submission_id.split('.')[1] !== saved.submission_id.split('.')[1],
    'the next explicit launch must use the current instance and a fresh ID');
  await checkLaunch.click();
  const freshAttempts = fx.bodies('/api/agent/launch').slice(attempts.length);
  check(freshAttempts.length === 2 && freshAttempts.every((body) => body.submission_id === fresh.submission_id),
    'recovering a launch must preserve its submission ID');
  await textUntil(page, '.banner', 'Waiting for codex', 'launch awaiting identity');
  check(JSON.stringify(await savedLaunch()) === JSON.stringify(fresh), 'waiting lost the submitted request');
  const emptyReads = fx.count('/api/agents');
  await until('another automatic poll while the conversation is missing', () => fx.count('/api/agents') > emptyReads);
  fx.live = { title: 'Phone agent', location: { group: { id: 0, name: 'Default' }, tab: { id: 1, name: 'Shell' } } };
  fx.rows = [row(fx, AGENT_ID, 'idle', fx.live)];
  await until('launched agent opens', () => exists(page, '#overflow-button'));
  check(await savedLaunch() === null, 'verified handoff kept the saved launch');
  check(fx.bodies('/api/agent/launch-status').some((body) => body.submission_id === fresh.submission_id
    && body.agent.session_id === REF7.session_id), 'handoff did not verify the saved launch and live identity');
  const opened = hashOf(page);
  await page.click('#overflow-button');
  malformed('/api/agent/destinations', {});
  await page.click('#action-move');
  const move = page.locator('#sheet-move');
  const submitMove = move.getByRole('button', { name: 'Move agent', exact: true });
  await retryMalformed(move, submitMove);
  await move.getByLabel('Group', { exact: true }).selectOption('4');
  await move.getByLabel('Tab', { exact: true }).selectOption('other');
  malformed('/api/agent/destinations', { current_group: 0, current_tab: 1, allow_new_group: true,
    groups: [{ id: 4, name: 'Review', tabs: [{ id: 5, name: 'Shell', incarnation: 7 }] }] });
  await move.getByRole('button', { name: 'Refresh destinations' }).click();
  await retryMalformed(move, submitMove);
  fx.fail.set('/api/agent/move', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'unavailable', message: 'Destination unavailable' } } });
  await submitMove.click();
  await textUntil(page, '#sheet-move [role="alert"]', 'Destination unavailable', 'move failure shown in picker');
  check(await move.getByLabel('Tab', { exact: true }).inputValue() === 'other', 'move lost the selected tab');
  await submitMove.click();
  await until('move form closed', async () => !(await exists(page, '#sheet-move')));
  check(hashOf(page) === opened, 'move left the conversation');
  await page.click('#overflow-button');
  await page.click('#action-move');
  await textUntil(page, '#sheet-move', 'Review (#4) · Shell (#5)', 'location refreshed after move');
  await page.keyboard.press('Escape');
  await until('move form dismissed', async () => !(await exists(page, '#sheet-move')));
  for (const confirm of [false, true]) {
    await page.click('#overflow-button');
    await page.click('#action-close');
    await textUntil(page, '#sheet-close-agent', 'Phone agent in browser-check · Review (#4)', 'close identifies agent and location');
    await page.locator('#sheet-close-agent').getByRole('button', { name: confirm ? 'Close agent' : 'Cancel', exact: true }).click();
    if (!confirm) check(fx.count('/api/agent/close') === 0 && hashOf(page) === opened, 'cancel closed the agent');
  }
  await textUntil(page, '#list-empty', 'No agents', 'returned to refreshed list');
  check(fx.count('/api/agent/close') === 1, 'sent multiple close requests');
}

async function holdResponse(page, path) {
  await page.evaluate((path) => { window.__yinzHoldResponse = path; }, path);
}

async function waitForHeldResponse(page) {
  await until('successful response held before delivery', () => page.evaluate(() => !!window.__yinzReleaseResponse));
}

async function releaseResponse(page) {
  await page.evaluate(() => { window.__yinzReleaseResponse(); delete window.__yinzReleaseResponse; });
  await nextFrame(page);
}

// At 1100px and wider Start is an inspector task (#task-start); below, the #sheet-start sheet.
async function manageClosedLaunchGroup(open, reopen, width = 320, newBranch = false) {
  const { page, fx } = await open({ viewport: { width, height: 640 } });
  const container = width >= 1100 ? '#task-start' : '#sheet-start';
  if (width >= 1100) await noModalEver(page);
  await useSlowPolling(page);
  const deleted = row(fx, AGENT_ID, 'idle', { tab_group: { id: 17, name: 'Old group' } });
  fx.rows = [deleted];
  await openApp(page, groupRoute('browser-check', 17));
  await page.locator(cardSelector(deleted.id)).waitFor();
  await holdResponse(page, '/api/agents');
  await page.click('#list-refresh');
  await waitForHeldResponse(page);
  await page.click('#start-agent');
  const sheet = page.locator(container);
  const start = sheet.getByRole('button', { name: 'Start agent', exact: true });
  const useActive = sheet.getByRole('button', { name: 'Start in active group' });
  const fill = async () => {
    await sheet.getByLabel('Provider').selectOption('codex');
    await sheet.getByLabel('Project').selectOption('Review');
    await sheet.getByLabel('Worktree').selectOption('/review');
  };
  await fill();
  const list = sheet.getByLabel('Worktree');
  const branch = sheet.getByLabel('Branch name');
  const filter = sheet.getByRole('searchbox');
  if (newBranch) {
    await filter.fill('topic-old');
    await list.selectOption('new');
    if (newBranch === 'edited') await branch.fill('manual');
  }
  fx.fail.set('/api/agent/launch', { mode: 'abort', times: 1 });
  await start.click();
  await textUntil(page, `${container} [role=alert]`, 'Cannot reach', 'uncertain launch');
  check(!await useActive.isVisible(), 'uncertain launch offered another destination');
  const [original] = fx.bodies('/api/agent/launch');
  check(original.group === 17, 'launch lost displayed group');
  fx.fail.set('/api/agent/launch', { mode: 'reply', times: 1, status: 409,
    body: { error: { code: 'destination_closed', message: 'The launch destination has closed.' } } });
  await sheet.getByRole('button', { name: 'Check launch' }).click();
  const current = row(fx, 'live:dev:8', 'idle', { tab_group: { id: 4, name: 'Current group' } });
  fx.rows = [current];
  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  await useActive.click();
  check(JSON.stringify(fx.bodies('/api/agent/launch')[1]) === JSON.stringify(original), 'retry changed submission');
  await releaseResponse(page);
  await until('fresh Agents read after the older response', () => fx.held.length === 1);
  check(hashOf(page) === '#/' && !await exists(page, cardSelector(deleted.id)), 'home selected the stale group');
  if (width >= 1100) {
    await until('the fresh Start form keeps focus inside the task', () => focusInside(page, 'task-start'));
  }
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  await until('home resolves to the fresh group', () => hashOf(page) === groupRoute('browser-check', 4));
  // The form carries over the launch that could not run, not the last one that did.
  await until('the launch being recovered fills the form', async () => await sheet.getByLabel('Provider').inputValue() === 'codex'
    && await list.inputValue() === (newBranch ? 'new' : '/review'));
  if (reopen) {
    await sheet.getByRole('button', { name: 'Cancel' }).click();
    await page.click('#start-agent');
    fx.fail.set('/api/agent/launch', { mode: 'reply', times: 1, status: 502,
      body: { error: { code: 'launch_failed', message: 'The reserved tab closed.' } } });
  }
  if (newBranch) {
    check(await branch.inputValue() === original.checkout.branch, 'active group lost the attempted branch');
    await list.selectOption('/review');
    await filter.fill('topic-new');
    await list.selectOption('new');
  } else await fill();
  await start.click();
  await until('fresh launch submitted', () => fx.bodies('/api/agent/launch').length === 3);
  const fresh = fx.bodies('/api/agent/launch')[2];
  if (newBranch) check(fresh.checkout.branch === (newBranch === 'edited' ? 'manual' : 'topic-new')
    && !Object.hasOwn(fresh, 'suggested'), 'active group lost the branch edit or reused the old suggestion');
  check(fresh.submission_id !== original.submission_id, 'fresh launch reused the original ID');
  if (reopen) {
    check(fresh.group === 4, 'reopened sheet did not target the fresh group');
    await textUntil(page, `${container} [role=alert]`, 'The reserved tab closed.', 'reserved tab failure shown');
    check(!await useActive.isVisible(), 'reserved tab failure offered another destination');
    check(await page.evaluate(() => sessionStorage.getItem('yinz.web.v1.pending-launch')) === JSON.stringify({ operation: 'launch', body: fresh }),
      'reserved tab failure lost the saved submission');
  } else {
    check(!Object.hasOwn(fresh, 'group'), 'active-group launch retained a destination');
  }
  if (width >= 1100) await noModalSeen(page, 'workbench launch recovery');
}

async function manageLateLaunch(open, returnToOrigin) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  await useSlowPolling(page);
  const first = row(fx, 'live:dev:8', 'idle');
  const session = returnToOrigin ? 'peer' : 'browser-check';
  const second = row(fx, 'live:dev:9', 'idle', { session, current_session: !returnToOrigin, tab_group: { id: 1, name: 'Review' } });
  fx.rows = [first, second];
  await openList(page);
  await switchGroup(page, session, 1);
  await page.click('#start-agent');
  const sheet = page.locator('#sheet-start');
  await sheet.getByLabel('Provider').selectOption('codex');
  await sheet.getByLabel('Project').selectOption('Review');
  await sheet.getByLabel('Worktree').selectOption('/review');
  await holdResponse(page, '/api/agent/launch');
  await sheet.getByRole('button', { name: 'Start agent', exact: true }).click();
  await waitForHeldResponse(page);
  await page.evaluate(() => history.back());
  await page.locator(cardSelector(first.id)).waitFor();
  const checkLaunch = sheet.getByRole('button', { name: 'Check launch' });
  if (returnToOrigin) {
    await page.evaluate(() => history.forward());
    await page.locator(cardSelector(second.id)).waitFor();
  } else {
    await page.click('#start-agent');
    await checkLaunch.waitFor();
  }
  const reads = () => page.evaluate(() => window.__yinzFetches.filter((r) => r.p === '/api/agents').length);
  const before = await reads();
  await releaseResponse(page);
  check(await reads() === before, 'abandoned launch refreshed the list');
  check(!(await exists(page, '#main .banner')), 'abandoned launch opened a wait banner');
  if (returnToOrigin) await page.click('#start-agent');
  await checkLaunch.waitFor();
  const [submitted] = fx.bodies('/api/agent/launch');
  check(returnToOrigin ? !Object.hasOwn(submitted, 'group') : submitted.group === 1,
    'launch did not use the displayed session and group');
  check(await page.evaluate(() => sessionStorage.getItem('yinz.web.v1.pending-launch')) === JSON.stringify({ operation: 'launch', body: submitted }),
    'abandoned launch lost the original submission');
  await checkLaunch.click();
  await until('retry uses original launch destination', () => fx.bodies('/api/agent/launch').length === 2);
  check(JSON.stringify(fx.bodies('/api/agent/launch')[1]) === JSON.stringify(submitted),
    'retry changed the launch after group navigation');
}

async function manageLaunchWait(open, mode) {
  const { page, fx, context } = await open({ viewport: { width: 320, height: 640 }, clock: mode === 'expiry' });
  if (mode === 'expiry') await useSlowPolling(page);
  fx.rows = [];
  await openApp(page, mode === 'dismiss' ? groupRoute('browser-check', 0) : '#/');
  await page.click('#start-agent');
  const sheet = page.locator('#sheet-start');
  await sheet.getByLabel('Provider').selectOption('codex');
  await sheet.getByLabel('Project').selectOption('Review');
  await sheet.getByLabel('Worktree').selectOption('/review');
  await sheet.getByRole('button', { name: 'Start agent', exact: true }).click();
  await textUntil(page, '.banner', 'Waiting for codex', 'waiting for conversation');
  const key = 'yinz.web.v1.pending-launch';
  let saved = await page.evaluate((key) => sessionStorage.getItem(key), key);
  if (mode === 'dismiss') check(JSON.parse(saved).body.group === 0, 'empty local group page lost group zero');
  const verification = '/api/agent/launch-status';
  if (mode === 'expiry') {
    await context.clock.fastForward(60001);
    await page.locator('#start-agent').waitFor();
  } else if (mode === 'restart') {
    fx.launchInstance = 'browser-instance-new';
    fx.retarget = true;
  } else {
    await holdResponse(page, verification);
  }
  fx.rows = [row(fx, AGENT_ID, 'idle')];
  await page.click('#list-refresh');
  await page.locator(cardSelector(AGENT_ID)).waitFor();
  if (mode === 'expiry') {
    const reads = fx.count('/api/agents');
    await context.clock.fastForward(10000);
    await nextFrame(page);
    check(fx.count('/api/agents') === reads, 'launch polling continued after expiry');
  }
  if (mode === 'leave') {
    await waitForHeldResponse(page);
    await page.locator(cardSelector(AGENT_ID) + ' .agent-open-area').click();
    await page.locator('#overflow-button').waitFor();
    await page.evaluate(() => history.back());
    await page.locator('#start-agent').waitFor();
    await releaseResponse(page);
  } else if (mode === 'superseded') {
    await waitForHeldResponse(page);
    const replacement = JSON.parse(saved);
    replacement.body.submission_id += '-replacement';
    saved = JSON.stringify(replacement);
    await page.evaluate(([key, value]) => sessionStorage.setItem(key, value), [key, saved]);
    await releaseResponse(page);
    await page.locator('#start-agent').waitFor();
  } else if (mode === 'candidate') {
    await waitForHeldResponse(page);
    fx.rows = [];
    await page.click('#list-refresh');
    await page.locator('#list-empty').waitFor();
    await releaseResponse(page);
    await page.locator('.banner').getByRole('button', { name: 'Dismiss' }).click();
  } else if (mode === 'dismiss') {
    await waitForHeldResponse(page);
    fx.rows = [row(fx, AGENT_ID, 'idle', { title: 'Updated while verifying' })];
    await page.click('#list-refresh');
    await textUntil(page, '.agent-card', 'Updated while verifying', 'another list poll during verification');
    await page.locator('.banner').getByRole('button', { name: 'Dismiss' }).click();
    await releaseResponse(page);
  } else if (mode === 'restart') {
    await textUntil(page, '#toast', 'server restarted', 'replacement instance rejected');
  }
  await page.click('#start-agent');
  await sheet.getByRole('button', { name: 'Check launch' }).waitFor();
  check(await sheet.getByRole('button', { name: 'Forget launch' }).isVisible(), 'forget missing after wait');
  check(saved && await page.evaluate((key) => sessionStorage.getItem(key), key) === saved, 'saved launch changed');
  check(fx.count('/api/agent/launch') === 1 && fx.count(verification) === (mode === 'expiry' ? 0 : 1),
    'unexpected launch or concurrent verification');
  check(!hashOf(page).startsWith('#/a/') && (mode === 'leave' || fx.count('/api/history') === 0), 'unverified conversation opened');
}

async function launchFromAgent(open, operation) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  await openDetail(page);
  const action = async (name) => {
    await page.click('#overflow-button');
    await page.click('#action-' + name);
  };
  const endpoint = '/api/agent/' + operation;
  const sheet = page.locator('#sheet-start');
  const kind = operation === 'fork' ? 'cursor' : 'codex';
  if (operation === 'fork') {
    await action('fork');
    await sheet.getByLabel('Provider').locator('option[value="cursor"]').waitFor({ state: 'attached' });
    check(await sheet.getByRole('button', { name: 'Fork agent' }).isDisabled(), 'Fork preselected a provider');
    check(await sheet.locator('option[value="codex"]').count() === 0, 'Fork offered the source provider');
    await sheet.getByRole('button', { name: 'Cancel' }).click();
    check(fx.count(endpoint) === 0, 'Cancel launched an agent');
  }
  fx.fail.set(endpoint, { mode: 'abort', times: 1 });
  await action(operation);
  if (operation === 'fork') {
    await sheet.getByLabel('Provider').selectOption(kind);
    await sheet.getByRole('button', { name: 'Fork agent' }).click();
  }
  await textUntil(page, '#sheet-start [role=alert]', 'Cannot reach', 'source launch reply lost');
  const [submitted] = fx.bodies(endpoint);
  check(submitted.agent.session_id === REF7.session_id, 'wrong source conversation');
  await sheet.getByRole('button', { name: 'Cancel' }).click();
  await action(operation === 'fork' ? 'dupe' : 'fork');
  const checkLaunch = sheet.getByRole('button', { name: 'Check launch' });
  if (operation === 'dupe') {
    await holdResponse(page, endpoint);
    await checkLaunch.click();
    await waitForHeldResponse(page);
    await page.evaluate(() => { window.location.hash = '#/'; });
    await page.locator('#start-agent').waitFor();
    const destination = groupRoute('browser-check', 0);
    await until('left source detail for its group', () => hashOf(page) === destination);
    await releaseResponse(page);
    await nextFrame(page);
    check(hashOf(page) === destination, 'late Dupe response navigated away');
    await page.click('#start-agent');
  }
  await checkLaunch.click();
  await textUntil(page, '.banner', 'Waiting for ' + kind, 'source launch recovered');
  const attempts = fx.bodies(endpoint);
  check(attempts.length === (operation === 'dupe' ? 3 : 2)
    && attempts.every((body) => JSON.stringify(body) === JSON.stringify(submitted)),
    'recovery changed the operation or body');
  const id = 'live:dev:9';
  fx.rows = [row(fx, AGENT_ID, 'idle'), row(fx, id, 'idle', { pane_id: 'terminal_9', provider: kind,
    ref: { id, kind, session_id: 'new-conversation' } })];
  await until('verified new conversation opened', () => decodeURIComponent(hashOf(page)).includes(id));
  check(fx.bodies('/api/agent/launch-status').some((b) => b.submission_id === submitted.submission_id
    && b.agent.session_id === 'new-conversation'), 'missing verification');
}

async function splitLaunchWait(open, forget) {
  const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
  await openDetail(page);
  const sheet = page.locator('#sheet-start');
  if (forget) {
    await page.click('#toolbar-fork');
    await page.locator('#toolbar-fork-strip [data-provider="muse"]').click();
  } else {
    await page.click('#toolbar-dupe');
  }
  const guidance = page.locator('.banner').filter({ hasText: forget ? 'Send Muse' : 'Waiting for codex' });
  await guidance.waitFor();
  check(!(await exists(page, '#sheet-start')), 'toolbar launch opened the start sheet');
  await page.click('#toolbar-keys');
  await keysTabReady(page, 'Send keys open during launch verification');
  await page.keyboard.press('Escape');
  await until('Escape closes the Keys drawer back to the inspector toggle', async () =>
    !(await exists(page, '#inspector-panel-keys')) && await activeId(page) === 'inspector-toggle');
  await guidance.waitFor();
  await domClick(page, '.event-read');
  await inspectorReaderReady(page, 'complete message text', 'event Reader open during launch verification');
  await page.keyboard.press('Escape');
  await guidance.waitFor();
  await page.click('#start-agent');
  if (forget) {
    await sheet.getByRole('button', { name: 'Forget launch' }).click();
    await page.locator('#sheet-forget-launch').getByRole('button', { name: 'Forget launch' }).click();
    await guidance.waitFor({ state: 'detached' });
    check(fx.count('/api/agent/launch-status') === 0, 'verified a forgotten Muse launch');
    return;
  }
  await sheet.getByRole('button', { name: 'Check launch' }).click();
  await until('both panes waiting for the launch', async () => await guidance.count() === 2);
  await page.setViewportSize({ width: 390, height: 640 });
  await until('only the detail wait remains', async () => await guidance.count() === 1);
  const id = 'live:dev:9';
  fx.rows = [row(fx, AGENT_ID, 'idle'), row(fx, id, 'idle', { pane_id: 'terminal_9',
    ref: { id, kind: 'codex', session_id: 'split-child' } })];
  await until('remaining detail wait verifies the child', () => decodeURIComponent(hashOf(page)).includes(id));
  check(fx.bodies('/api/agent/launch-status').some((body) => body.agent.session_id === 'split-child'),
    'child opened without launch verification');
}

async function dismissDetailLaunch(open) {
  const { page, fx } = await open();
  await openDetail(page);
  const origin = hashOf(page);
  await page.click('#overflow-button');
  await page.click('#action-dupe');
  const guidance = page.locator('.banner').filter({ hasText: 'Waiting for codex' });
  await guidance.waitFor();
  await holdResponse(page, '/api/agent/launch-status');
  const id = 'live:dev:9';
  fx.rows = [row(fx, AGENT_ID, 'idle'), row(fx, id, 'idle', { pane_id: 'terminal_9',
    ref: { id, kind: 'codex', session_id: 'dismissed-child' } })];
  await waitForHeldResponse(page);
  await guidance.getByRole('button', { name: 'Dismiss' }).click();
  await releaseResponse(page);
  await guidance.waitFor({ state: 'detached' });
  await nextFrame(page);
  check(hashOf(page) === origin, 'dismissed launch opened the child');
}

async function manageMuseLaunch(open) {
  const { page, fx, context } = await open({ viewport: { width: 320, height: 640 }, clock: true });
  const launch = '/api/agent/launch';
  const verification = '/api/agent/launch-status';
  const key = 'yinz.web.v1.pending-launch';
  const savedLaunch = () => page.evaluate((key) => sessionStorage.getItem(key), key);
  const muse = { id: AGENT_ID, kind: 'muse', session_id: 'muse-conversation' };
  const pane = launchPanes.get('muse');
  fx.rows = [row(fx, AGENT_ID, 'idle', {
    title: 'Muse', provider: 'muse', pane_id: pane, ref: { ...muse, session_id: '' },
    run: null, can_prompt: false,
  }), ...Array.from({ length: 16 }, (_, i) => row(fx, `live:dev:${30 + i}`, 'idle'))];
  await openList(page);
  const list = groupRoute('browser-check', 0);
  await until('Muse agent group route', () => hashOf(page) === list);
  const banner = page.locator('.banner');
  const guidance = banner.getByText(`Send Muse its first prompt in the Yinz terminal ${pane} (session browser-check).`, { exact: true });
  const sheet = page.locator('#sheet-start');
  async function scrollDownList() {
    const top = await page.evaluate(() => {
      window.scrollTo({ top: 800, behavior: 'instant' });
      return window.scrollY;
    });
    check(Math.abs(top - 800) <= 1, 'long list did not reach the requested scroll position');
    return top;
  }
  await scrollDownList();
  await page.locator('#start-agent').click();
  await sheet.getByLabel('Provider').selectOption('muse');
  await sheet.getByLabel('Project').selectOption('Review');
  await sheet.getByLabel('Worktree').selectOption('/review');
  await sheet.getByRole('button', { name: 'Start agent', exact: true }).click();
  await guidance.waitFor();
  check(await banner.evaluate((el) => {
    const rect = el.getBoundingClientRect();
    return document.activeElement === el && rect.top >= document.getElementById('list-header').getBoundingClientRect().bottom - 1
      && rect.bottom <= innerHeight + 1;
  }), 'launch banner did not receive focus or fit below the header');
  await page.keyboard.press('Tab');
  const dismiss = banner.getByRole('button', { name: 'Dismiss' });
  check(await dismiss.evaluate((el) => el === document.activeElement), 'Tab did not reach Dismiss from the instructions');
  const readingPosition = await scrollDownList();
  fx.rows[1] = row(fx, fx.rows[1].id, 'idle', { title: 'Polled card' });
  await textUntil(page, cardSelector(fx.rows[1].id), 'Polled card', 'list polled after the launch');
  check(await page.evaluate(() => scrollY) === readingPosition, 'a later poll moved the list');
  const saved = await savedLaunch();
  check(saved && fx.count(verification) === 0, 'incomplete Muse identity started verification or lost the receipt');

  await page.keyboard.press('Enter');
  check(await savedLaunch() === saved, 'dismissing Muse guidance lost the receipt');
  await page.locator('#start-agent').click();
  await sheet.getByRole('button', { name: 'Check launch' }).click();
  await guidance.waitFor();
  check(fx.count(launch) === 2 && fx.bodies(launch).every((body) => JSON.stringify(body) === JSON.stringify(JSON.parse(saved).body)),
    'checking Muse did not reuse the original submission');
  await context.clock.fastForward(60001);
  check(await guidance.isVisible() && await savedLaunch() === saved && fx.count(verification) === 0,
    'Muse guidance expired or checked an incomplete identity');

  await holdResponse(page, verification);
  fx.rows = [row(fx, AGENT_ID, 'idle', { title: 'Muse', provider: 'muse', pane_id: pane, ref: muse })];
  await waitForHeldResponse(page);
  const [request] = fx.bodies(verification);
  check(fx.count(verification) === 1 && request.submission_id === JSON.parse(saved).body.submission_id
    && JSON.stringify(request.agent) === JSON.stringify(muse), 'verification used a different Muse launch or identity');
  check(hashOf(page) === list && await savedLaunch() === saved, 'Muse opened or cleared the receipt before verification');
  await releaseResponse(page);
  await until('verified Muse conversation opens', () => hashOf(page) === detailHash() && exists(page, '#overflow-button'));
  check(await savedLaunch() === null, 'verified Muse handoff kept the receipt');
}

async function manageLateClose(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const other = 'live:dev:8';
  fx.rows = [row(fx, AGENT_ID, 'idle'), row(fx, other, 'idle')];
  await openList(page);
  const list = hashOf(page);
  await page.locator(cardSelector(AGENT_ID) + ' .agent-open-area').click();
  await page.click('#overflow-button');
  await page.click('#action-close');
  await holdResponse(page, '/api/agent/close');
  await page.locator('#sheet-close-agent').getByRole('button', { name: 'Close agent', exact: true }).click();
  await waitForHeldResponse(page);
  await page.evaluate(() => history.back());
  await page.locator(cardSelector(other) + ' .agent-open-area').click();
  await textUntil(page, '#timeline', 'Stored run-8', 'second conversation opened');
  const opened = hashOf(page);
  const entry = await page.evaluate(() => history.state.yinzIndex);
  await releaseResponse(page);
  check(hashOf(page) === opened && await page.evaluate(() => history.state.yinzIndex) === entry, 'late close replaced the detail entry');
  check(fx.count('/api/agent/close') === 1, 'close was resent');
  await page.evaluate(() => history.back());
  await until('back to the originating list', () => hashOf(page) === list);
  await page.evaluate(() => history.forward());
  await textUntil(page, '#timeline', 'Stored run-8', 'second conversation retained in history');
}

async function peerDesktopFocus(open) {
  const { page, fx, peer } = await openScopedPeer(open);
  const focus = async (status, body) => {
    fx.fail.set('/api/agent/focus', { mode: 'reply', times: 1, status, body });
    await page.click('#overflow-button');
    await sheetReady(page, 'sheet-overflow', 'Focus actions are available');
    check(!(await exists(page, '#action-move, #action-dupe, #action-fork, #action-close')), 'peer offered local management actions');
    await page.click('#action-focus');
  };
  for (const message of ['Focus is temporarily unavailable while the peer publishes its renamed session.', 'No terminal attached']) {
    await focus(409, { error: { code: 'unavailable', message } });
    await textUntil(page, '#toast', message, 'native Focus reason');
    check(await page.locator('#composer-input').isEnabled(), 'Focus-only failure disabled the composer');
    check(await page.locator('#tab-term').isEnabled(), 'Focus-only failure disabled Screen');
  }
  await page.click('#tab-term');
  await textUntil(page, '.xterm-rows', '2. No', 'screen remains readable');
  await page.locator('.screen-keys .quick-key').first().click();
  await until('key goes to the same peer', () => fx.bodies('/api/agent/keys').some((body) => body.agent.id === peer.detail_id));
  await focus(200, { ok: false });
  await textUntil(page, '#toast', 'cannot read', 'unconfirmed Focus response');
  await focus(200, { ok: true });
  await textUntil(page, '#toast', `Desktop switched to session ${peer.session}`, 'verified switch');
  await focus(409, { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } });
  await textUntil(page, '#toast', 'The agent changed or disappeared.', 'changed peer message');
  await until('changed peer loses guarded controls', async () =>
    await page.locator('#tab-term').isDisabled() && !(await exists(page, '#composer-input, #overflow-button, .screen-keys')));
}

async function scopedPeerRetry(open) {
  const { page, fx, peer, replacement } = await openScopedPeer(open);
  await saveUnknownPeerPrompt(page, fx);
  fx.fail.set('/api/agent/prompt', { mode: 'reply', times: 1, status: 409,
    body: { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } } });
  // The retry snapshot misses before the next History snapshot observes the loss.
  await page.click('#submission-retry');
  await until('retry receives the typed cache miss', () => fx.count('/api/agent/prompt', 'POST') === 2);
  await assertPeerRecovery(page, ['Original attempted prompt', 'Independent edited draft']);
  fx.rows = [replacement];
  await page.reload();
  await assertPeerRecovery(page, ['Original attempted prompt', 'Independent edited draft']);
  fx.rows = [peer, replacement];
  await until('same binding offers same-ID retry after verification', () => exists(page, '#submission-retry'));
  check(await valueOf(page, '#composer-input') === 'Independent edited draft', 'reverification lost the edited draft');
  check(fx.count('/api/agent/prompt', 'POST') === 2, 'reverification retried automatically');
  await page.click('#submission-retry');
  await until('one more explicit retry', () => fx.count('/api/agent/prompt', 'POST') === 3);
  const bodies = fx.bodies('/api/agent/prompt');
  check(bodies.every((body) => JSON.stringify(body) === JSON.stringify(bodies[0])) &&
    bodies[0].agent.id === peer.detail_id, 'the original POST body changed');
  await until('successful retry clears its pending attempt', async () => !(await exists(page, '#submission-retry')));
  check(await valueOf(page, '#composer-input') === 'Independent edited draft', 'successful retry erased the edit');
}

async function scopedPeerInitialLookupFailure(open) {
  for (const run of ['peer-retained', '']) {
    const { page, fx, peer, replacement, hash } = await openScopedPeer(open, { run });
    await saveUnknownPeerPrompt(page, fx);
    const path = run ? '/api/history' : '/api/agents';
    fx.fail.set(path, { mode: 'reply', times: Infinity, status: 503,
      body: { error: { code: 'unavailable', message: 'First lookup failed' } } });
    await page.reload();
    await until('failure offers lookup Retry', () => exists(page, '#banner-offline button'));
    await assertPeerRecovery(page, ['Original attempted prompt', 'Independent edited draft']);
    if (run) {
      await openApp(page, `${hash}&bind=0`);
      await until('stored run remains unbound on error', () => exists(page, '#banner-stored'));
      check(!(await exists(page, '.stale-submissions, #composer-input')), 'stored run revealed scoped text');
      await openApp(page, hash);
      await assertPeerRecovery(page, ['Original attempted prompt', 'Independent edited draft']);
    }
    fx.rows = [replacement];
    fx.fail.delete(path);
    await page.locator('#banner-offline button').click();
    await until('lookup confirms peer is unavailable', () => exists(page, '#banner-agent-gone'));
    await assertPeerRecovery(page, ['Original attempted prompt', 'Independent edited draft']);
    fx.rows = [peer];
    await until('only the original peer restores retry', () => exists(page, '#submission-retry'));
    check(await valueOf(page, '#composer-input') === 'Independent edited draft', 'the saved edit changed');
    check(fx.count('/api/agent/prompt', 'POST') === 1, 'recovery sent a prompt');
  }
}

async function scopedPeerDiscards(open) {
  for (const what of ['attempted prompt', 'edited draft', 'shared saved text']) {
    const { page, fx, peer, replacement } = await openScopedPeer(open);
    await saveUnknownPeerPrompt(page, fx);
    const attempt = 'Original attempted prompt';
    const edit = 'Independent edited draft';
    const shared = what === 'shared saved text';
    if (shared) await page.locator('#composer-input').fill(attempt);
    fx.rows = [replacement];
    await assertPeerRecovery(page, shared ? [attempt] : [attempt, edit]);
    const before = fx.log.filter(({ path, method }) => method === 'POST' && path.startsWith('/api/agent/')).length;
    await page.getByRole('button', { name: `Discard ${what}`, exact: true }).click();
    await page.reload();
    await until('peer remains unavailable on reload', () => exists(page, '#banner-agent-gone'));
    const keepingAttempt = what === 'edited draft';
    if (shared) {
      check(!(await exists(page, '.stale-submissions')), 'shared discard left saved texts');
    } else {
      await assertPeerRecovery(page, [keepingAttempt ? attempt : edit]);
    }
    fx.rows = [peer, replacement];
    await until('peer returns after discard', () => page.locator('#composer-input').isEnabled());
    check(await valueOf(page, '#composer-input') === (what === 'attempted prompt' ? edit : ''), 'discard changed the surviving edit');
    check(await exists(page, '#submission-retry') === keepingAttempt, 'discard changed the wrong pending attempt');
    check(fx.log.filter(({ path, method }) => method === 'POST' && path.startsWith('/api/agent/')).length === before,
      'discard or reload posted a live request');
  }
}

async function olderPeerHistory(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const reason = 'Live controls are unavailable until the peer publishes its identity. Refresh Agents and reopen the card.';
  const old = row(fx, 'live:older-peer:11', 'waiting', { current_session: false, session: 'older-peer',
    run: 'older-run', title: 'Older peer with history', can_prompt: false });
  const runless = row(fx, 'live:older-peer:12', 'waiting', { ...old, id: 'live:older-peer:12',
    run: '', title: 'Older peer without history', prompt_unavailable: reason });
  const omitted = row(fx, 'live:older-peer:13', 'waiting', { ...runless, id: 'live:older-peer:13',
    title: 'Older peer without hook guidance', prompt_unavailable: null });
  const { published } = peerDetailRows(fx);
  fx.rows = [old, runless, omitted, published];
  await openList(page);
  for (const [unavailable, explanation] of [[runless, reason], [omitted, 'Refresh Agents to try again']]) {
    const card = page.locator(cardSelector(unavailable.id));
    check((await card.textContent()).includes(explanation), 'runless card omitted availability guidance');
    check(await card.getByRole('link').count() === 0, 'runless older peer offered a live link');
    for (const key of await card.locator('.quick-key').all()) check(await key.isDisabled(), 'older peer key was enabled');
  }
  for (const link of ['.agent-open-area', '.agent-open']) {
    const start = fx.log.length;
    await page.locator(cardSelector(old.id)).locator(link).click();
    await textUntil(page, '#timeline', 'Stored older-run message', 'older waiting card opens stored Timeline');
    // A reopened timeline can render cached text before its history request arrives.
    await until('stored history request for ' + link, () => fx.log.slice(start).some(({ path }) => path === '/api/history'));
    check(await page.getAttribute('#tab-timeline', 'aria-selected') === 'true', 'stored link selected Screen');
    check(await page.locator('#tab-term').isDisabled() && !(await exists(page, '#composer-input')), 'stored route enabled controls');
    await domClick(page, '#detail-back');
    await until('return to older cards', () => exists(page, cardSelector(old.id)));
  }
  const reads = fx.log.filter(({ path }) => path === '/api/history');
  check(reads.every(({ query }) => query.get('run') === old.run && !query.has('agent')), 'stored fallback did not request only the stored run');
  check(!fx.log.some(({ path }) => path.startsWith('/api/agent/')), 'older peer issued a live request');
  await switchGroup(page, 'new-peer', 0);
  await page.locator(cardSelector(published.id)).locator('.agent-open').click();
  await until('valid waiting peer uses Screen', () => fx.bodies('/api/agent/term').some((body) => body.agent.id === published.detail_id));
  check(await page.getAttribute('#tab-term', 'aria-selected') === 'true', 'valid waiting route lost Screen');
}

async function nextWaitingAgent(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const firstGroup = { id: 0, name: 'First' };
  const first = row(fx, AGENT_ID, 'waiting', { tab_group: firstGroup });
  const second = row(fx, 'live:dev:8', 'waiting', { tab_group: { id: 1, name: 'Second' } });
  const idle = Array.from({ length: 15 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle', { tab_group: firstGroup }));
  fx.rows = [first, second, ...idle];
  fx.counts = { waiting: 5, busy: 0, idle: idle.length };
  await openList(page);
  const shortcut = page.locator('#list-next-waiting');
  const card = (row) => page.locator(cardSelector(row.id));
  const focused = (row) => until(`jump focuses and reveals ${row.id}`, async () =>
    await exists(page, cardSelector(row.id)) && card(row).locator('.agent-open-area').evaluate((el) => {
      const rect = el.getBoundingClientRect();
      return document.activeElement === el && rect.top >= Math.max(...['#list-header', '.section-title'].map((s) => document.querySelector(s)).filter(Boolean).map((e) => e.getBoundingClientRect().bottom)) - 1 &&
        rect.bottom <= innerHeight + 1;
    }));
  const next = async (from, to) => {
    await page.keyboard.press('Tab');
    check(await card(from).locator('.card-waiting-next').evaluate((el) => document.activeElement === el),
      'ordinary Tab did not reach the adjacent repeat control');
    await page.keyboard.press('Enter');
    await focused(to);
  };
  check(await textOf(page, '.need-count') === '5 need you', 'shortcut replaced the native count');
  await shortcut.focus();
  await page.keyboard.press('Enter');
  await focused(first);
  await next(first, second);
  check(hashOf(page) === groupRoute('browser-check', 1) && !(await exists(page, cardSelector(first.id))), 'cross-group jump did not switch pages');
  await next(second, first);
  await noHorizontalOverflow(page, 'adjacent waiting control at phone width');
  fx.rows = [second, first, ...idle];
  await page.click('#switch-group');
  await until('poll reverses waiting groups in the picker', async () =>
    (await page.locator('#sheet-groups .group-link').evaluateAll((links) => links[0]?.hash)) === groupRoute('browser-check', 1));
  check(hashOf(page) === groupRoute('browser-check', 0), 'group reordering switched the current page');
  await page.keyboard.press('Escape');
  await card(first).locator('.agent-open-area').focus();
  await next(first, second);
  await page.keyboard.press('Enter');
  await until('ordinary Enter opens the focused card', async () => decodeURIComponent(await hashOf(page)).includes(second.id));
  await domClick(page, '#detail-back');
  await until('return to the same Agents page', async () =>
    hashOf(page) === groupRoute('browser-check', 1) && await exists(page, cardSelector(second.id)));
  fx.rows = [first, ...idle];
  await until('removal empties the group page', () => exists(page, '#list-empty'));
  await shortcut.focus();
  await page.keyboard.press('Enter');
  await focused(first);
  check(!(await exists(page, '.card-waiting-next')), 'a single waiting agent retained the adjacent shortcut');
  fx.rows = idle;
  await until('shortcut hides when no rendered waiting card remains', async () => !(await shortcut.count()));
  check(await textOf(page, '.need-count') === '5 need you', 'hook-hidden waiting cards changed the native count');
  check(fx.count('/api/agent/keys', 'POST') === 0, 'shortcut sent a key');
}

async function whitespaceSessionHeadings(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const first = row(fx, 'live:build team:7', 'idle', { session: 'build team', current_session: false });
  const second = row(fx, 'live:build  team:7', 'idle', { session: 'build  team', current_session: false });
  fx.rows = [first, second];
  await openList(page);

  const assertLabels = async (expected) => {
    const links = page.locator('#sheet-groups .group-link');
    const visible = await links.allInnerTexts();
    check(new Set(visible).size === 2, 'the two headings look identical');
    for (const [index, [marker, session]] of expected.entries()) {
      const accessible = `Default · 1 agent ${marker} · Session build team`;
      check(await page.getByRole('link', { name: accessible, exact: true }).count() === 1, `wrong accessible group link: ${accessible}`);
      check(visible[index].includes(`${marker} · Session ${session}`), `visible heading lost its marker or literal spacing: ${JSON.stringify(visible[index])}`);
      check(await links.nth(index).locator('.section-session-spelling').textContent() === session, 'the literal session name changed');
    }
    await noHorizontalOverflow(page, 'whitespace-colliding session headings at 320px');
  };
  const expected = [['2 of 2', first.session], ['1 of 2', second.session]];
  await page.click('#switch-group');
  await assertLabels(expected);
  fx.rows = [second, first];
  await until('poll reverses the picker order', async () =>
    await page.locator('#sheet-groups .group-link').first().getAttribute('href') === groupRoute(second.session, 0));
  await assertLabels(expected.slice().reverse());
  await page.getByRole('link', { name: 'Default · 1 agent 1 of 2 · Session build team', exact: true }).click();
  await until('picker opens the distinct owning session', async () =>
    hashOf(page) === groupRoute(second.session, 0) && await exists(page, cardSelector(second.id)));
}

async function agentListPollFocus(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const initial = { id: 0, name: 'Initial group' };
  const destination = { id: 1, name: 'Destination' };
  const other = row(fx, 'live:dev:9', 'idle', { tab_group: { id: 2, name: 'Other group' } });
  const agent = row(fx, AGENT_ID, 'waiting', { tab_group: initial });
  const neighbor = row(fx, 'live:dev:8', 'idle', { tab_group: destination });
  const tall = Array.from({ length: 14 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle', { tab_group: destination }));
  fx.rows = [agent, neighbor, ...tall, other];
  await openList(page);

  const quickKey = page.locator(cardSelector(agent.id)).getByRole('button', { name: 'Key 1', exact: true });
  const geometry = () => quickKey.evaluate((el) => {
    const { top, bottom } = el.getBoundingClientRect();
    const headerBottom = Math.max(...['#list-header', '.section-title'].map((s) => document.querySelector(s)).filter(Boolean).map((e) => e.getBoundingClientRect().bottom));
    return {
      active: document.activeElement === el, visible: top >= headerBottom - 1 && bottom <= innerHeight + 1,
      documentTop: top + scrollY, viewport: innerHeight, scroll: scrollY,
    };
  });
  const assertFocusedInView = async (label) => {
    const g = await geometry();
    check(g.active && g.visible, `${label}: ${JSON.stringify(g)}`);
    return g;
  };
  await quickKey.focus();
  await assertFocusedInView('initial quick key');
  const oldKey = await quickKey.elementHandle();
  const moved = { ...agent, tab_group: destination };
  fx.rows = [moved, neighbor, ...tall, other];
  await until('automatic poll moves the focused agent off the page', () => exists(page, '#list-empty'));
  check(hashOf(page) === groupRoute('browser-check', 0), 'poll navigated to the destination page');
  check(await oldKey.evaluate((el) => !el.isConnected), 'the group move did not replace the control');
  check(await page.evaluate(() => document.activeElement === document.body), 'focus moved to another control');
  await switchGroup(page, 'browser-check', destination.id);
  await quickKey.focus();
  const beforeReorder = await assertFocusedInView('destination quick key');
  const movedKey = await quickKey.elementHandle();

  fx.rows = [other, ...tall, moved, neighbor];
  await until('automatic poll reorders the cards on the selected page', async () =>
    await page.locator('.agent-card').first().getAttribute('data-agent-id') === tall[0].id);
  const afterReorder = await assertFocusedInView('quick key after card reorder');
  check(await movedKey.evaluate((el) => document.activeElement === el), 'card reorder replaced the focused node');
  check(afterReorder.documentTop - beforeReorder.documentTop > beforeReorder.viewport, 'card reorder did not displace the quick key far enough');
  await page.keyboard.press('Enter');
  await until('focused quick key posts', () => fx.count('/api/agent/keys', 'POST') === 1);
  await until('quick key completes', () => quickKey.isEnabled());
  check(JSON.stringify(fx.bodies('/api/agent/keys')) === JSON.stringify([{ agent: REF7, keys: ['1'] }]),
    'Enter did not send exactly one key for the original conversation');

  await quickKey.focus();
  await page.evaluate(() => window.scrollTo(0, 0));
  const scrolledAway = await geometry();
  check(scrolledAway.active && !scrolledAway.visible && scrolledAway.scroll === 0, 'manual scroll did not move the key out of view');
  const renamed = { ...destination, name: 'Destination renamed' };
  fx.rows = [other, ...[...tall, moved, neighbor].map((agent) => ({ ...agent, tab_group: renamed }))];
  await until('poll applies rename while scrolled away', () => quickKey.evaluate((el, name) =>
    el.closest('.agent-section').querySelector('.section-name').textContent === name, renamed.name));
  const afterManualScroll = await geometry();
  check(afterManualScroll.active && !afterManualScroll.visible && afterManualScroll.scroll === 0, 'poll undid manual scrolling');
}

async function agentListPollFocusGuards(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const original = row(fx, AGENT_ID, 'waiting');
  const quickKey = page.locator(cardSelector(original.id)).getByRole('button', { name: 'Key 1', exact: true });
  const hasBodyFocus = () => page.evaluate(() => document.activeElement === document.body);
  fx.rows = [original];
  await openList(page);

  await quickKey.focus();
  fx.rows = [row(fx, original.id, 'busy')];
  await until('poll removes quick key from working agent', async () => await quickKey.count() === 0);
  check(await hasBodyFocus(), 'focus moved to a different control when the quick key disappeared');

  fx.rows = [original];
  await until('poll restores waiting agent', () => quickKey.isEnabled());
  await quickKey.focus();
  fx.rows = [{ ...original, ref: null }];
  await until('poll renders disabled quick key', () => quickKey.isDisabled());
  check(await hasBodyFocus(), 'focus moved to a disabled replacement');

  fx.rows = [original];
  await until('poll enables quick key', () => quickKey.isEnabled());
  await quickKey.focus();
  const priorKey = await quickKey.elementHandle();
  fx.rows = [{ ...original, ref: REF7B, run: 'run-7b' }];
  await until('poll publishes replacement conversation in the same card', () =>
    page.locator(cardSelector(original.id)).getByRole('link', { name: 'Open', exact: true })
      .evaluate((el) => el.hash.includes('run-7b')));
  check(await priorKey.evaluate((el) => !el.isConnected) && await hasBodyFocus(), 'replacement conversation inherited quick-key focus');
  await page.keyboard.press('Enter');
  check(fx.count('/api/agent/keys', 'POST') === 0, 'Enter sent a key to a retargeted or unavailable agent');
}

async function agentListPollFocusOutsideCards(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const original = row(fx, AGENT_ID, 'waiting');
  const customRow = { ...original, html: `${original.html}<span class="hook-focus" tabindex="0">Hook content</span>` };
  const nextGroup = { id: 1, name: 'Destination' };
  fx.rows = [customRow];
  await openList(page);

  const refresh = page.getByRole('button', { name: 'Refresh', exact: true });
  await refresh.focus();
  fx.rows = [{ ...customRow, tab_group: nextGroup }];
  await until('poll moves card off the page while Refresh is focused', () => exists(page, '#list-empty'));
  check(await refresh.evaluate((el) => document.activeElement === el), 'poll stole focus from the header');

  await switchGroup(page, 'browser-check', nextGroup.id);
  const hook = page.locator('.hook-focus');
  await hook.focus();
  check(await hook.evaluate((el) => document.activeElement === el), 'hook control did not receive focus');
  fx.rows = [customRow];
  await until('poll moves the card with custom content off the page', () => exists(page, '#list-empty'));
  check(await page.evaluate(() => document.activeElement === document.body), 'poll restored focus to hook content');
}

async function swampAppearance(open) {
  // Playwright Firefox drops the context colorScheme when these COOP pages swap browsing
  // context groups, so the media emulation is reapplied (and verified) after each navigation.
  const emulate = async (page, scheme) => {
    await page.emulateMedia({ colorScheme: scheme });
    const dark = await page.evaluate(() => matchMedia('(prefers-color-scheme: dark)').matches);
    check(dark === (scheme === 'dark'), `could not emulate prefers-color-scheme: ${scheme}`);
  };
  for (const scheme of ['light', 'dark']) {
    const width = scheme === 'light' ? 1024 : 390;
    const { page } = await open({ colorScheme: scheme, viewport: { width, height: 844 } });
    const fonts = [];
    page.on('request', (r) => { if (r.resourceType() === 'font') fonts.push(r.url()); });
    const [font] = await Promise.all([
      page.waitForResponse((r) => r.url() === ORIGIN + latinFont, { timeout: 10000 }),
      page.goto(`${ORIGIN}/login`),
    ]);
    await waitLogin(page);
    await emulate(page, scheme);
    check(font.ok() && (await font.headerValue('content-type')) === 'font/woff2', 'login font response');
    check((await font.body()).length < 10240, 'login font exceeds 10 KiB');
    check(fonts.length === 1 && fonts[0] === ORIGIN + latinFont, 'cold login requested extra fonts');
    check(await page.evaluate(() => getComputedStyle(document.body).backgroundColor === 'rgb(10, 10, 10)'),
      `login canvas under ${scheme} preference`);
    fs.mkdirSync(RESULTS_DIR, { recursive: true });
    await page.screenshot({ path: path.join(RESULTS_DIR, `login-${width}.png`), mask: [page.locator('#password')] });
    const glyph = page.locator('#login-status');
    await glyph.evaluate((el) => { el.textContent = '\uea60'; }); // cod-add
    await waitForAppFont(page, 'U+100-10FFFF');
    check(fonts.includes(ORIGIN + extendedFont), 'Codicon did not request the extended subset');
    await signIn(page);
    await until('agent cards', () => exists(page, 'li.agent-card'));
    await emulate(page, scheme);
    const card = await page.evaluate(() => getComputedStyle(document.querySelector('li.agent-card:not(:has([aria-current="page"]))')).backgroundColor);
    check(card === 'rgb(26, 26, 26)', `card surface under ${scheme} preference`);
    await page.evaluate((hash) => { location.hash = hash; }, detailHash('run-7', 'term'));
    await terminalFits(page);
    await page.screenshot({ path: path.join(RESULTS_DIR, `term-${width}.png`), mask: [page.locator('#composer-input')] });
  }
}

async function safeAreaManifest(open) {
  const { page } = await open();
  async function checkInstallationMetadata() {
    const path = pathOf(page);
    const icons = await page.evaluate(() => {
      if (document.querySelector('meta[name="apple-mobile-web-app-status-bar-style"]')) {
        throw new Error('Let iOS select the status bar style');
      }
      return [...document.querySelectorAll('link[rel~="apple-touch-icon"]')]
        .map((icon) => icon.getAttribute('href'));
    });
    check(icons.length > 0, `no Apple touch icon on ${path}`);
    for (const href of icons) {
      check(href?.startsWith('/static/') && new URL(href, ORIGIN).origin === ORIGIN,
        `invalid Apple touch icon on ${path}: ${href}`);
      await page.evaluate(async (href) => {
        const image = new Image();
        image.src = href;
        await image.decode();
      }, href);
    }
  }
  await page.goto(`${ORIGIN}/login`);
  await waitLogin(page);
  await checkInstallationMetadata();
  const r = await page.evaluate(async () => {
    const css = await (await fetch('/static/app.css')).text();
    const link = document.querySelector('link[rel="manifest"]');
    const manifest = link ? await (await fetch(link.getAttribute('href'))).json() : null;
    return {
      css: ['top', 'bottom', 'left', 'right'].every((s) => css.includes(`env(safe-area-inset-${s}`)),
      parsed: [...document.styleSheets].some((s) => s.href && s.href.endsWith('/static/app.css') && s.cssRules.length > 20),
      href: link && link.getAttribute('href'),
      viewport: (document.querySelector('meta[name="viewport"]') || {}).content || '',
      manifest: manifest && manifest.background_color === '#0a0a0a' && manifest.theme_color === '#0a0a0a'
        && manifest.display === 'standalone' && Array.isArray(manifest.icons) && manifest.icons.length > 0,
    };
  });
  check(r.css, 'app.css lacks env(safe-area-inset-*) for every edge');
  check(r.parsed, 'app.css did not load as a stylesheet');
  check(r.href === '/static/manifest.webmanifest', `manifest link ${r.href}`);
  check(r.viewport.includes('viewport-fit=cover'), 'viewport meta lacks viewport-fit=cover');
  check(r.manifest, 'manifest is not a standalone app manifest with icons');
  await signIn(page);
  await until('the authenticated app', () => exists(page, '#app .app'), NAVIGATION_TIMEOUT);
  await checkInstallationMetadata();
}

async function installedPhoneHeader(open) {
  const { page } = await open();
  await openDetail(page);
  // Firefox has no installed-iOS display mode. Supply its media features
  // and insets to the shipped CSS, leaving the layout rules untouched.
  const sizes = await page.locator('#detail-header').evaluate(async (header) => {
    const css = await (await fetch('/static/app.css')).text();
    const sheet = new CSSStyleSheet();
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    const measure = (standalone, inset) => {
      sheet.replaceSync(css
        .replace(/\(-webkit-touch-callout:\s*none\)/g, '(position: sticky)')
        .replace(/\(display-mode:\s*standalone\)/g, standalone ? '(min-width: 0px)' : '(max-width: 0px)')
        .replace(/env\(safe-area-inset-top[^)]*\)/g, `${inset}px`));
      const style = getComputedStyle(header);
      return { pinned: style.position === 'sticky' && style.top === '0px', padding: parseFloat(style.paddingTop) };
    };
    return { tab: measure(false, 24), portrait: measure(true, 24), landscape: measure(true, 0) };
  });
  check(!sizes.tab.pinned && sizes.portrait.pinned && sizes.landscape.pinned,
    `only the installed detail header should stick: ${JSON.stringify(sizes)}`);
  check(sizes.portrait.padding >= sizes.tab.padding + 40 && sizes.tab.padding === sizes.landscape.padding + 24,
    `the installed header must clear the system blur only with a top inset: ${JSON.stringify(sizes)}`);
}

async function sheetsKeyboard(open) {
  const { page, fx } = await open();
  await openList(page);
  await page.evaluate(() => document.activeElement && document.activeElement.blur());
  await tabUntil(page, 'menu-button', { max: 6 });
  await page.keyboard.press('Enter');
  await until('menu sheet with focus inside', async () => (await exists(page, '#sheet-menu')) && focusInside(page, 'sheet-menu'));
  check(await page.evaluate(() => document.body.classList.contains('scroll-locked')), 'background scroll not locked');
  await assertTrap(page, 'sheet-menu');
  await page.keyboard.press('Escape');
  await until('menu closed', async () => !(await exists(page, '#sheet-menu')));
  check((await activeId(page)) === 'menu-button', 'focus not restored to the menu button');
  check(!(await page.evaluate(() => document.body.classList.contains('scroll-locked'))), 'scroll lock not released');

  // Waiting for focus first would hide a frame in which the dialog is mounted
  // but Escape still goes to the page. Observe the DOM before the next paint.
  await page.evaluate(() => {
    const observer = new MutationObserver(() => {
      const menu = document.getElementById('sheet-menu');
      if (!menu) return;
      observer.disconnect();
      const escape = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
      const focused = menu.contains(document.activeElement);
      document.activeElement.dispatchEvent(escape);
      window.__yinzFirstEscape = { focused, handled: escape.defaultPrevented };
    });
    observer.observe(document.body, { childList: true, subtree: true });
  });
  await page.keyboard.press('Enter');
  await until('first Escape dispatched on mount', () => page.evaluate(() => !!window.__yinzFirstEscape));
  const first = await page.evaluate(() => window.__yinzFirstEscape);
  check(first.focused && first.handled, 'a newly opened sheet missed focus or its first Escape');
  await until('first Escape returns to the opener', async () => !(await exists(page, '#sheet-menu')) && await activeId(page) === 'menu-button');

  await page.evaluate((h) => { location.hash = h; }, detailHash());
  await until('overflow button', () => exists(page, '#overflow-button'));
  await page.evaluate(() => document.activeElement && document.activeElement.blur());
  await tabUntil(page, 'overflow-button', { max: 10 });
  await page.keyboard.press('Enter');
  await until('actions sheet', async () => (await exists(page, '#sheet-overflow')) && focusInside(page, 'sheet-overflow'));
  const actionStops = await page.locator('#sheet-overflow button:enabled').count();
  await assertTrap(page, 'sheet-overflow', actionStops);
  await tabUntil(page, 'action-keys', { max: actionStops });
  await page.keyboard.press('Enter');
  await until('keys sheet', async () => (await exists(page, '#sheet-keys')) && focusInside(page, 'sheet-keys'));
  for (const key of ['1', 'enter']) {
    for (let i = 0; i < 30; i += 1) {
      if (await page.evaluate((k) => document.activeElement && document.activeElement.dataset.key === k, key)) break;
      await page.keyboard.press('Tab');
    }
    await page.keyboard.press('Enter');
  }
  await until('composed key sequence', async () => (await textOf(page, '#keys-sequence')) === '1 Enter');
  await tabUntil(page, 'keys-send', { max: 30 });
  await page.keyboard.press('Enter');
  await until('keys result', async () => ((await textOf(page, '#keys-result')) || '').includes('keys delivered <img'));
  check(JSON.stringify(fx.bodies('/api/agent/keys').at(-1)) === JSON.stringify({ agent: REF7, keys: ['1', 'enter'] }), 'send keys body mismatch');
  await noInjection(page);
  // Send is only aria-disabled while sending and once the sequence clears, so it keeps focus.
  check(await exists(page, '#sheet-keys') && await activeId(page) === 'keys-send', 'keys sheet closed or Send lost focus before Escape');
  await page.keyboard.press('Escape');
  await until('keys sheet closed', async () => !(await exists(page, '#sheet-keys')));
  check((await activeId(page)) === 'overflow-button', 'focus not restored to the actions button');
  // Interrupt needs a confirmation and sends exactly one Esc.
  await page.keyboard.press('Enter');
  await until('actions sheet', async () => (await exists(page, '#sheet-overflow')) && focusInside(page, 'sheet-overflow'));
  await tabUntil(page, 'action-interrupt', { max: 6 });
  await page.keyboard.press('Enter');
  await until('interrupt confirmation', async () => (await exists(page, '#sheet-interrupt-confirm')) && focusInside(page, 'sheet-interrupt-confirm'));
  const before = fx.count('/api/agent/keys');
  await tabUntil(page, 'action-interrupt-confirm', { max: 4 });
  await page.keyboard.press('Enter');
  await until('interrupt request', () => fx.count('/api/agent/keys') === before + 1);
  check(JSON.stringify(fx.bodies('/api/agent/keys').at(-1).keys) === '["esc"]', 'interrupt did not send a single esc');
  await until('interrupt toast', async () => (await textOf(page, '#toast')).includes('Interrupt'));
}

async function composerKeyboard(open) {
  const { page, fx } = await open();
  await openDetail(page);
  await until('enabled composer', () => page.evaluate(() => { const e = document.getElementById('composer-input'); return e && !e.disabled; }));
  await page.evaluate(() => document.activeElement && document.activeElement.blur());
  await tabUntil(page, 'composer-input', { max: 120 });
  const draft = 'Run the focused tests\nReport the results';
  await page.keyboard.type('Run the focused tests');
  const input = page.locator('#composer-input');
  await input.dispatchEvent('keydown', { key: 'Enter', isComposing: true });
  await input.dispatchEvent('keydown', { key: 'Enter', repeat: true });
  await page.keyboard.press('Shift+Enter');
  await page.keyboard.type('Report the results');
  check(await valueOf(page, '#composer-input') === draft && fx.count('/api/agent/prompt') === 0,
    'Shift+Enter did not preserve the multiline draft');
  await page.keyboard.press('Tab');
  check((await activeId(page)) === 'composer-send', 'Tab from the composer did not reach Send');
  await page.keyboard.press('Shift+Tab');
  check((await activeId(page)) === 'composer-input', 'Shift+Tab from Send did not reach the composer');
  await page.keyboard.press('Enter');
  await until('prompt request', () => fx.count('/api/agent/prompt') === 1);
  const body = fx.bodies('/api/agent/prompt')[0];
  check(body.text === draft && JSON.stringify(body.agent) === JSON.stringify(REF7) && UUID.test(body.submission_id), 'prompt body mismatch');
  await until('draft cleared after submitted', async () => (await valueOf(page, '#composer-input')) === '');
  await input.press('Enter');
  check(await input.inputValue() === '' && fx.count('/api/agent/prompt') === 1, 'Enter changed or submitted an empty draft');
  // Past prompts sheet by keyboard, with focus restored to its opener.
  await page.focus('#composer-input');
  await page.keyboard.press('Shift+Tab');
  check((await activeId(page)) === 'composer-prompts', 'Shift+Tab from the composer did not reach Past prompts');
  await page.keyboard.press('Enter');
  await until('prompts filter focused', async () => (await activeId(page)) === 'prompts-filter');
  await until('prompt list', () => exists(page, '#sheet-prompts .prompt-item'));
  await page.keyboard.type('commit');
  await until('filtered prompts', () => page.evaluate(() => document.querySelectorAll('#sheet-prompts .prompt-item').length === 1));
  await assertTrap(page, 'sheet-prompts', 4);
  await page.focus('#sheet-prompts .prompt-item');
  await page.keyboard.press('Enter');
  await until('picked prompt in draft', async () => (await valueOf(page, '#composer-input')) === 'Commit the change');
  check(!(await exists(page, '#sheet-prompts')), 'prompts sheet still open');
  check((await activeId(page)) === 'composer-prompts', 'focus not restored to Past prompts');
  check(fx.count('/api/agent/prompt') === 1, 'picking a prompt sent it');
  await tabUntil(page, 'composer-send', { max: 3 });
  await page.keyboard.press('Enter');
  await until('Send button submits the picked prompt', () => fx.bodies('/api/agent/prompt')[1]?.text === 'Commit the change');
}

async function answerQuestion(open) {
  const { page, fx } = await open({ width: 390 });
  fx.live.run = 'run-7';
  const group = { token: 'first', questions: [
    { id: 'color', header: 'Color', question: 'Which colors?', multiple: true, custom: false,
      options: [{ label: 'Red', description: 'Warm' }, { label: 'Blue', description: 'Cool' }] },
    { id: 'note', header: 'Note', question: 'What note?', secret: true, custom: true, options: [] },
  ] };
  fx.live.pending_question = group;
  await openDetail(page);
  const form = page.locator('.question-form');
  const mounted = await form.elementHandle();
  async function interruptLookup() {
    delete fx.live.pending_question;
    fx.live.question_unavailable = true;
    await fixturePoll(page, fx);
  }
  async function resolveLookup(question) {
    delete fx.live.question_unavailable;
    fx.live.pending_question = question;
    await fixturePoll(page, fx);
  }
  const red = form.getByRole('checkbox', { name: /Red/ });
  const blue = form.getByRole('checkbox', { name: /Blue/ });
  const note = form.locator('input[type=password]');
  const submit = form.getByRole('button', { name: 'Submit answers' });
  await red.focus();
  await page.keyboard.press('Space');
  await blue.check();
  await note.fill('fixture answer');
  fx.latest += 1;
  await interruptLookup();
  check(await mounted.evaluate(el => el.isConnected), 'question form unmounted during lookup failure');
  check(await exists(page, `#timeline [data-key="e${fx.latest}"]`), 'timeline stopped refreshing during question lookup failure');
  check(await red.isDisabled() && await blue.isDisabled() && await note.isDisabled() && await submit.isDisabled(),
    'unavailable question remained editable');
  check(await red.isChecked() && await blue.isChecked() && await note.inputValue() === 'fixture answer',
    'unavailable question lost the draft');
  await form.evaluate(el => el.requestSubmit());
  await resolveLookup(group);
  check(await mounted.evaluate(el => el.isConnected), 'question form unmounted during lookup recovery');
  await until('Submit takes clicks once the form has settled', () => submit.isEnabled());
  check(await note.isEnabled() && await red.isChecked() && await blue.isChecked()
    && await note.inputValue() === 'fixture answer', 'same-token recovery lost the draft');
  check(fx.count('/api/agent/question/answer') === 0, 'submitted while the question was unavailable');
  await noHorizontalOverflow(page, 'grouped question');
  fx.fail.set('/api/agent/question/answer', { mode: 'reply', times: 1, status: 503,
    body: { error: { code: 'unavailable', message: 'Provider reply timed out' } } });
  // The first history page predates the POST outcome. Hold its successor as well.
  fx.fail.set('/api/history', { mode: 'hold', times: 2 });
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await until('held history before answer submission', () => fx.held.length === 1);
  const releaseHistory = async () => {
    const [status, json] = fixtureReply(fx, fx.log.findLast(entry => entry.path === '/api/history'));
    await fx.held.shift().fulfill({ status, json });
  };
  await submit.press('Enter');
  await textUntil(page, '.question-form [role="status"]', 'Checking whether', 'awaiting question confirmation');
  await releaseHistory();
  await until('held owner confirmation', () => fx.held.length === 1);
  check(await submit.isDisabled(), 'pre-submission read enabled an uncertain retry');
  await page.click('#tab-details');
  await page.click('#tab-timeline');
  check(await submit.isDisabled() && await note.inputValue() === 'fixture answer', 'tab switch lost the pending draft');
  await releaseHistory();
  await until('owner reconfirmed the same token', () => submit.isEnabled());
  await submit.press('Enter');
  await form.waitFor({ state: 'hidden' });
  const [body] = fx.bodies('/api/agent/question/answer');
  check(JSON.stringify(body.submission.answers) === JSON.stringify([
    { id: 'color', choices: [0, 1], text: null }, { id: 'note', choices: [], text: 'fixture answer' },
  ]) && body.submission.token === 'first', 'wrong grouped answers');
  await resolveLookup({ ...group, token: 'second' });
  await red.check();
  await note.fill('second draft');
  await interruptLookup();
  await resolveLookup({ ...group, token: 'third' });
  check(!await red.isChecked() && !await note.inputValue(), 'replacement token inherited old answers');
  await red.check();
  await note.fill('prior conversation');
  fx.live.ref = { ...REF7B };
  await fixturePoll(page, fx);
  check(!await red.isChecked() && !await note.inputValue(), 'new conversation inherited same-token answers');
  await blue.check();
  await note.fill('leaving this agent');
  delete fx.live.ref;
  await page.evaluate(hash => { location.hash = hash; }, detailHash('run-7', 'timeline', 'live:dev:8'));
  await until('replacement agent has a fresh question', async () => await form.isVisible() && !await note.inputValue());
  check(!await blue.isChecked(), 'different agent inherited same-token choices');
  await red.check();
  await note.fill('closed in the terminal');
  await interruptLookup();
  await resolveLookup(null);
  await form.waitFor({ state: 'hidden' });
  await interruptLookup();
  check(!await form.isVisible(), 'failed lookup revived a closed question');
  check(fx.count('/api/agent/question/answer') === 2, 'terminal resolution repeated a web answer');
}

async function answerPermission(open) {
  const { page, fx } = await open({ width: 390 });
  fx.live.run = 'run-7';
  fx.live.ref = { ...REF7, kind: 'claude' };
  const path = '/api/agent/question/answer';
  const command = `printf '%s' '<script>' > fixture.txt`;
  const bidiCodes = ['061C', '200E', '200F', '202A', '202B', '202C', '202D', '202E', '2066', '2067', '2068', '2069'];
  const bidi = bidiCodes.map(code => String.fromCodePoint(parseInt(code, 16))).join('');
  const tool = { token: 'tool', permission: {
    kind: 'tool', name: 'Bash\u202E',
    input_preview: JSON.stringify({ command, bidi }, null, 2),
  } };
  fx.live.pending_permission = tool;
  await openDetail(page);
  const card = page.locator('.permission-card');
  const allow = card.getByRole('button', { name: 'Allow once' });
  const respond = page.getByRole('button', { name: 'Respond in terminal' });
  const toolPreview = await card.locator('pre').textContent();
  check(!await respond.isVisible(), 'terminal response offered alongside a web permission card');
  const toolHeading = await card.locator('h3').textContent();
  check(toolPreview === JSON.stringify({ command, bidi }, null, 2)
    .replace(bidi, bidiCodes.map(code => '\\u' + code).join('')), 'permission card lost tool argument text or escapes');
  check(toolHeading === 'Allow Claude to use Bash\\u202E?', 'tool name did not show its bidi escape');
  check(!/\p{Bidi_Control}/u.test(toolPreview + toolHeading), 'raw bidi control in the tool card');
  await noHorizontalOverflow(page, 'tool permission');
  delete fx.live.pending_permission;
  fx.live.question_unavailable = true;
  await fixturePoll(page, fx);
  check(await allow.isDisabled(), 'unverified permission could be approved');
  delete fx.live.question_unavailable;
  fx.live.pending_permission = tool;
  await fixturePoll(page, fx);
  await allow.click();
  await card.waitFor({ state: 'hidden' });
  await until('tool decision', () => fx.count(path) === 1);
  const allowed = fx.bodies(path)[0].submission;
  check(exactKeys(allowed, ['token', 'decision']) && allowed.token === 'tool' && allowed.decision === 'allow',
    'wrong tool decision payload');

  fx.live.pending_permission = { token: 'plan', permission: { kind: 'plan', plan: '# Fixture plan\n\nRun \u2067the checks\u2069.' } };
  await fixturePoll(page, fx);
  const planPreview = await card.locator('pre').textContent();
  check(planPreview === '# Fixture plan\n\nRun \\u2067the checks\\u2069.', 'permission card lost plan text or escapes');
  check(!/\p{Bidi_Control}/u.test(planPreview), 'raw bidi control in the plan card');
  await card.getByRole('button', { name: 'Keep planning' }).click();
  await card.waitFor({ state: 'hidden' });
  await until('plan decision', () => fx.count(path) === 2);
  const denied = fx.bodies(path)[1].submission;
  check(exactKeys(denied, ['token', 'decision']) && denied.token === 'plan' && denied.decision === 'deny',
    'wrong plan decision payload');

  await respond.waitFor();
  fx.live.state = 'idle';
  await fixturePoll(page, fx);
  await respond.waitFor({ state: 'hidden' });
  fx.live.state = 'waiting';
  fx.live.wait_needs_a_person = true;
  fx.live.waiting_on = 'mcp__fixture__interact';
  await fixturePoll(page, fx);
  await respond.click();
  await page.locator('#panel-term').waitFor();
  await until('terminal snapshot', () => fx.count('/api/agent/term') > 0);
  check(fx.count(path) === 2 && fx.count('/api/agent/keys') === 0 && fx.count('/api/agent/prompt') === 0,
    'opening Term sent a permission decision or terminal input');
}

async function timelineResponseSpinner(open) {
  const { page, fx } = await open();
  const spinner = '#timeline .timeline-spinner';
  const promptPath = '/api/agent/prompt';
  const historyPath = '/api/history';
  const fillHeld = async (entry) => {
    const [status, json] = fixtureReply(fx, entry);
    await fx.held.shift().fulfill({ status, json });
  };
  const send = async () => {
    await page.locator('#composer-input').fill('Run the focused tests');
    await domClick(page, '#composer-send');
  };

  fx.live.state = 'idle';
  await openDetail(page);
  check(!(await exists(page, spinner)), 'idle agent shows a spinner');
  const pinned = await scrollState(page);
  check(pinned.overflow && pinned.bottomGap <= 1, `idle Timeline must start overflowing and pinned (gap ${pinned.bottomGap}px)`);
  fx.live.state = 'busy';
  await fixturePoll(page, fx);
  check(await exists(page, spinner), 'external activity did not show a spinner at the bottom');
  const busyGap = (await scrollState(page)).bottomGap;
  check(busyGap <= 1, `spinner left a ${busyGap}px gap at the bottom of the pinned Timeline`);
  fx.live.state = 'idle';
  await fixturePoll(page, fx);
  check(!(await exists(page, spinner)), 'spinner remained when external activity ended');

  fx.fail.set(promptPath, { mode: 'hold', times: 1 });
  await send();
  await until('held prompt', () => fx.held.length === 1);
  await textUntil(page, '#timeline [role="status"]', 'Waiting for agent…', 'pending prompt status');
  check(await page.locator(spinner).isVisible(), 'missing spinner while sending');
  check(await page.locator(spinner).evaluate((el) => getComputedStyle(el).animationName) === 'none', 'spinner animates with reduced motion');
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  check(await page.locator(spinner).evaluate((el) => getComputedStyle(el).animationName) === 'spin', 'spinner does not animate');

  fx.fail.set(historyPath, { mode: 'hold', times: 1 });
  await until('held pre-confirmation history request', () => fx.held.length === 2);
  await fillHeld(fx.log.find((e) => e.path === promptPath));
  await until('draft cleared after confirmation', async () => (await valueOf(page, '#composer-input')) === '');
  check(await exists(page, spinner), 'confirmation hid the spinner before the agent state arrived');
  fx.fail.set(historyPath, { mode: 'hold', times: 1 });
  await fillHeld(fx.log.findLast((e) => e.path === historyPath));
  await until('held post-confirmation history request', () => fx.held.length === 1);
  check(await exists(page, spinner), 'pre-confirmation history hid the spinner');

  fx.live.state = 'busy';
  await fillHeld(fx.log.findLast((e) => e.path === historyPath));
  await textUntil(page, '.detail-summary .state-badge', 'Working', 'working agent state');
  check(await exists(page, spinner), 'working agent lost its spinner');
  fx.latest += 1;
  fx.live.state = 'idle';
  await fixturePoll(page, fx);
  check(await exists(page, `#timeline [data-key="e${fx.latest}"]`), 'the reply was not rendered');
  check(!(await exists(page, spinner)), 'spinner remained after the reply and idle state');

  await page.locator('#timeline').evaluate((el) => { el.scrollTop = 0; });
  await nextFrame(page);
  const anchor = await timelineAnchor(page);
  fx.live.state = 'busy';
  await fixturePoll(page, fx);
  check(await exists(page, spinner), 'externally started activity did not show a spinner');
  await sameAnchor(page, anchor, 'spinner appeared');
  check(!(await exists(page, '#timeline-new')), 'spinner was counted as a new message');
  fx.live.state = 'waiting';
  await fixturePoll(page, fx);
  check(!(await exists(page, spinner)), 'agent that needs input still shows a spinner');
  await sameAnchor(page, anchor, 'spinner disappeared');

  fx.prompt = 'rejected';
  fx.fail.set(promptPath, { mode: 'hold', times: 1 });
  await send();
  await until('held rejected prompt', () => fx.held.length === 1);
  check(await exists(page, spinner), 'spinner did not show while the rejected prompt was in flight');
  await fillHeld(fx.log.findLast((e) => e.path === promptPath));
  await until('prompt rejection', () => exists(page, '#submission-failed'));
  check(!(await exists(page, spinner)), 'rejected prompt still shows a spinner');

  fx.live.state = 'busy';
  await fixturePoll(page, fx);
  check(await exists(page, spinner), 'working agent did not show a spinner before opening history');
  await domClick(page, '#tab-details');
  check(!(await exists(page, '.timeline-spinner')), 'spinner leaked into Details');
  await domClick(page, '#details-previous');
  await textUntil(page, '#timeline', 'Stored run-6', 'stored run content');
  check(!(await exists(page, spinner)), 'stored run shows a spinner');
}

async function peerTimelineHandoff(open, recorded) {
  const { context, page, fx } = await open({ clock: true });
  const detailId = peerSelector('a');
  const peerId = 'live:peer:7';
  const run = recorded ? 'run-7' : '';
  const spinner = '#timeline .timeline-spinner';
  const promptPath = '/api/agent/prompt';
  const statusPath = recorded ? '/api/history' : '/api/agents';
  const badge = '.detail-summary .state-badge';
  const setActivity = (state, hookAt) => {
    fx.rows = [row(fx, peerId, state, {
      detail_id: detailId, last_hook_at_ms: hookAt, current_session: false, session: 'peer', run,
    })];
  };
  const poll = () => refreshFixture(page, fx, statusPath);
  const send = async () => {
    const before = fx.count(promptPath);
    await page.locator('#composer-input').fill('Run the focused tests');
    await domClick(page, '#composer-send');
    await until('peer draft cleared after confirmation', async () => fx.count(promptPath) > before && (await valueOf(page, '#composer-input')) === '');
    check(fx.bodies(promptPath).at(-1)?.agent?.id === detailId, 'prompt did not use the scoped peer ref');
    return page.evaluate(() => Date.now());
  };
  const confirm = async () => {
    await idle(page);
    const before = fx.count(statusPath);
    const confirmedAt = await send();
    await context.clock.runFor(150);
    await until('confirmation started a status refresh', () => fx.count(statusPath) > before);
    await idle(page);
    check(await exists(page, spinner), 'post-confirmation cached idle response hid the peer spinner');
    return confirmedAt;
  };
  const advanceTo = async (time) => context.clock.runFor(time - await page.evaluate(() => Date.now()));

  setActivity('idle', 10);
  await openApp(page, detailHash(run, 'timeline', detailId));
  await textUntil(page, badge, 'Idle', 'idle peer state');
  await pauseClock(context, page);
  check(!(await exists(page, spinner)), 'idle peer shows a spinner before submitting');

  await confirm();
  setActivity('busy', 10);
  await poll();
  await textUntil(page, badge, 'Working', 'fresh busy peer state');
  check(await exists(page, spinner), 'fresh busy state failed to take over the peer spinner');
  setActivity('idle', 10);
  await poll();
  await textUntil(page, badge, 'Idle', 'peer finished working');
  check(!(await exists(page, spinner)), 'the peer handoff lingered after a busy state took over');

  await confirm();
  setActivity('idle', 9);
  await poll();
  check(await exists(page, spinner), 'an older idle hook report cleared the handoff');

  fx.fail.set(statusPath, { mode: 'hold', times: 1 });
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await until('held peer status request', () => fx.held.length === 1);
  await send();
  await context.clock.runFor(150);
  setActivity('idle', 11);
  const [status, json] = fixtureReply(fx, fx.log.findLast((e) => e.path === statusPath));
  await fx.held.shift().fulfill({ status, json });
  await idle(page);
  check(await exists(page, spinner), 'a status read started before the second confirmation cleared its handoff');
  await poll();
  check(!(await exists(page, spinner)), 'newer idle hook report did not clear the peer handoff');

  const first = await confirm();
  const second = await confirm();
  await advanceTo(first + 10000);
  await idle(page);
  check(await exists(page, spinner), 'the first confirmation timer cleared the second handoff');
  await advanceTo(second + 9999);
  await idle(page);
  check(await exists(page, spinner), 'unchanged peer status cleared the handoff before 10 seconds');
  await context.clock.runFor(1);
  await until('peer handoff expired at 10 seconds', async () => !(await exists(page, spinner)));
}

async function hiddenTimelineConfirmation(open) {
  const { context, page, fx } = await open({ clock: true });
  const detailId = peerSelector('a');
  const promptPath = '/api/agent/prompt';
  const statusPath = '/api/history';
  fx.rows = [row(fx, 'live:peer:7', 'idle', {
    detail_id: detailId, current_session: false, session: 'peer', run: 'run-7',
  })];
  await openDetail(page, detailHash('run-7', 'timeline', detailId));
  await pauseClock(context, page);
  await idle(page);

  fx.fail.set(promptPath, { mode: 'hold', times: 1 });
  await page.locator('#composer-input').fill('Run the focused tests');
  await domClick(page, '#composer-send');
  await until('held prompt before hiding', () => fx.held.length === 1);
  await setDocumentHidden(page, true);
  const before = await fetchCount(page, statusPath);
  const [status, json] = fixtureReply(fx, fx.log.findLast((e) => e.path === promptPath));
  await fx.held.shift().fulfill({ status, json });
  await until('draft cleared while hidden', async () => (await valueOf(page, '#composer-input')) === '');
  await context.clock.runFor(3500);
  check(await fetchCount(page, statusPath) === before, 'hidden confirmation started a status GET');

  await setDocumentHidden(page, false);
  await until('foreground started a status GET', async () => (await fetchCount(page, statusPath)) === before + 1);
  await idle(page);
}

async function readerPrepend(open) {
  const { page, fx } = await open();
  await openDetail(page);
  await domClick(page, '.tools-group');
  await until('tools reader', async () => ((await textOf(page, '#sheet-reader')) || '').includes('tool call: cargo test'));
  await domClick(page, '#reader-more');
  await until('older tool records', async () => ((await textOf(page, '#sheet-reader')) || '').includes('older tool record'));
  check(!(await exists(page, '#reader-more')), 'reader offers more after the last page');
  check(fx.log.some((e) => e.path === '/api/tools' && e.query.has('before') && e.query.has('range')), 'older tools read lacked range+before');
  await sheetReady(page, 'sheet-reader', 'focus inside the tools reader');
  await page.keyboard.press('Escape');
  await until('reader closed', async () => !(await exists(page, '#sheet-reader')));
  check(await page.evaluate(() => document.activeElement && document.activeElement.classList.contains('tools-group')), 'focus not restored to the tools group');
  await domClick(page, '.event-read');
  await until('event reader', async () => ((await textOf(page, '#sheet-reader')) || '').includes('complete message text'));
  await sheetReady(page, 'sheet-reader', 'focus inside the event reader');
  await page.keyboard.press('Escape');
  await until('reader closed', async () => !(await exists(page, '#sheet-reader')));

  const s = await scrollState(page);
  check(s.overflow, 'timeline does not scroll; fixture too short for anchoring checks');
  await page.evaluate(() => { document.getElementById('timeline').scrollTop = 0; });
  await nextFrame(page);
  const anchor = await page.evaluate(() => {
    const n = document.querySelector('#timeline [data-key]');
    return { key: n.getAttribute('data-key'), top: n.getBoundingClientRect().top };
  });
  check(anchor.key === 'e20', `unexpected first item ${anchor.key}`);
  await domClick(page, '#timeline-earlier');
  await until('prepended older page', () => exists(page, '#timeline [data-key="e1"]'));
  await nextFrame(page);
  const after = await page.evaluate((k) => ({
    top: document.querySelector(`#timeline [data-key="${k}"]`).getBoundingClientRect().top,
    scrollTop: document.getElementById('timeline').scrollTop,
  }), anchor.key);
  check(Math.abs(after.top - anchor.top) <= 2, `prepend moved the anchor from ${Math.round(anchor.top)} to ${Math.round(after.top)}`);
  check(after.scrollTop > 0, 'prepend did not keep the reading position');
  check(!(await exists(page, '#timeline-earlier')), 'Load earlier still offered after the first event');
  // Delivery replies repeat the newest page's earlier cursor; exhausted history stays exhausted.
  const olderReads = () => fx.log.filter((e) => e.path === '/api/history' && e.query.has('before')).length;
  const reads = olderReads();
  await waitPolls(page, fx);
  check(!(await exists(page, '#timeline-earlier')), 'Load earlier returned after delivery polls');
  check(olderReads() === reads, 'an exhausted timeline read older pages again');
}

async function cachedTimelineRevisit(open) {
  const { page, fx } = await open();
  const historyPath = '/api/history';
  const timelineEvent = (revision) => `#timeline [data-key="e${revision}"]`;
  const cardLink = (agent) => `${cardSelector(agent)} .agent-open-area`;
  const backToList = async () => {
    await domClick(page, '#detail-back');
    await until('returned to the agent list', () => exists(page, cardLink(AGENT_ID)));
  };

  fx.live.state = 'idle';
  fx.rows = [row(fx, AGENT_ID, 'idle'), row(fx, 'live:dev:8', 'busy')];
  await openList(page);
  await domClick(page, cardLink(AGENT_ID));
  await until('first chat timeline', () => exists(page, timelineEvent(45)));
  await domClick(page, '#timeline-earlier');
  await until('older page in the first chat', () => exists(page, timelineEvent(1)));
  await backToList();
  await domClick(page, cardLink('live:dev:8'));
  await textUntil(page, '#timeline', 'Stored run-8 message 5', 'second chat timeline');
  check(!(await exists(page, timelineEvent(45))), 'second chat rendered the first chat’s messages');
  await backToList();

  fx.latest = 46;
  fx.fail.set(historyPath, {
    mode: 'hold', times: 1,
    matches: ({ query }) => query.get('run') === 'run-7',
  });
  await domClick(page, cardLink(AGENT_ID));
  await until('held history refresh for the reopened chat', () => fx.held.length === 1);
  check(await exists(page, timelineEvent(45)) && await exists(page, timelineEvent(1)),
    'reopened chat did not render both cached pages before its first response');
  check(!(await exists(page, timelineEvent(46))), 'held delivery appeared before its response');
  check(!(await exists(page, '#composer-input')) && !(await exists(page, '#overflow-button')),
    'cached history enabled live controls before verification');
  const refresh = fx.log.findLast(({ path, query }) => path === historyPath && query.get('run') === 'run-7');
  check(refresh.query.get('after_revision') === '46' && !refresh.query.has('before')
    && refresh.query.get('agent') === AGENT_ID, 'reopened chat did not resume its bound delivery cursor');

  const [status, json] = fixtureReply(fx, refresh);
  await fx.held.shift().fulfill({ status, json });
  await until('new message and verified controls', async () =>
    await exists(page, timelineEvent(46)) && await exists(page, '#composer-input'));
  check(await page.locator(timelineEvent(46)).count() === 1, 'delivered message was duplicated');
  check(await exists(page, timelineEvent(1)) && await exists(page, timelineEvent(45)),
    'delivery replaced cached history');
  check(!(await exists(page, '#timeline-earlier')), 'delivery restored an exhausted older-history cursor');

  await backToList();
  const timezone = 'America/Chicago';
  await page.evaluate((timeZone) => {
    const resolvedOptions = Intl.DateTimeFormat.prototype.resolvedOptions;
    Intl.DateTimeFormat.prototype.resolvedOptions = function () {
      return { ...resolvedOptions.call(this), timeZone };
    };
  }, timezone);
  fx.fail.set(historyPath, {
    mode: 'hold', times: 1,
    matches: ({ query }) => query.get('run') === 'run-7',
  });
  await domClick(page, cardLink(AGENT_ID));
  await until('held history request after the timezone change', () => fx.held.length === 1);
  const newVisit = fx.log.findLast(({ path, query }) => path === historyPath && query.get('run') === 'run-7');
  check(newVisit.query.get('tz') === timezone, 'reopened chat did not send the new timezone');
  check(!newVisit.query.has('after_revision') && !newVisit.query.has('before'), 'reopened chat reused the old timezone’s cursors');
  check(!(await exists(page, '#timeline .event')), 'reopened chat rendered the old timezone’s history');

  const [newStatus, newJson] = fixtureReply(fx, newVisit);
  await fx.held.shift().fulfill({ status: newStatus, json: newJson });
  await until('new timezone history and older-page control', async () =>
    await exists(page, timelineEvent(46)) && await exists(page, '#timeline-earlier'));
}

async function delayedTimelineFont(open) {
  const login = await open();
  await openApp(login.page, '#/', { remember: true });
  const storageState = await login.context.storageState();
  for (const pinned of [false, true]) {
    const { page } = await open({ storageState });
    let held;
    await page.route(ORIGIN + latinFont, (route) => { held = route; });
    await page.goto(ORIGIN + '/' + detailHash(), { waitUntil: 'commit' });
    await until('font request held and timeline populated', () => held && exists(page, '#timeline .event'));
    await until('timeline initially pinned', async () => (await scrollState(page)).atBottom);
    if (!pinned) {
      await page.locator('#timeline').evaluate((el) => { el.scrollTop = el.scrollHeight / 2; });
      await nextFrame(page);
      check(!(await scrollState(page)).atBottom, 'could not scroll into history');
    }
    const anchor = await timelineAnchor(page);
    const timeline = page.locator('#timeline');
    const before = await timeline.evaluate((el) => el.scrollHeight);
    await held.fallback();
    await waitForAppFont(page);
    await nextFrame(page);
    check(await timeline.evaluate((el) => el.scrollHeight) !== before, 'font swap must rewrap the fixture');
    if (pinned) check((await scrollState(page)).atBottom, 'font swap detached the timeline from the bottom');
    else await sameAnchor(page, anchor, 'delayed font swap');
  }
}

async function openCardTimeline(open, clock = false) {
  const { page, fx, context } = await open({ viewport: { width: 1280, height: 800 }, clock });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  const publish = (revision) => {
    fx.latest = revision;
    fx.live = { last_reply: { revision, text: runEvent('run-7', revision).markdown, truncated: false } };
    fx.rows = [row(fx, AGENT_ID, 'busy', fx.live)];
  };
  publish(46);
  await openDetail(page);
  await idle(page);
  return { page, fx, context, publish };
}

async function listAheadOfTimeline(open, hidden = false) {
  const { page, fx, publish } = await openCardTimeline(open);
  await holdResponse(page, '/api/history');
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await waitForHeldResponse(page);
  await until('only the old history response remains', () => page.evaluate(() => window.__yinzOpen === 1));
  const before = fx.count('/api/history');
  publish(47);
  if (hidden) fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  await domClick(page, '#list-refresh');
  if (hidden) {
    await until('held list response', () => fx.held.length === 1);
    await setDocumentHidden(page, true);
    await fx.held.shift().fulfill({ json: agents(fx) });
  }
  await textUntil(page, '.agent-reply', 'Message 47', 'new reply on the agent card');
  if (hidden) await setDocumentHidden(page, false);
  check(fx.count('/api/history') === before, 'history reads overlapped');
  await releaseResponse(page);
  await textUntil(page, '#timeline', 'Message 47', 'Timeline catches up to the card without waiting for the next poll');
  check(fx.count('/api/history') === before + 1, 'one new reply should trigger one read');
  const read = fx.log.findLast((e) => e.path === '/api/history');
  check(read.query.get('after_revision') === '47', 'catch-up skipped the next unread revision');
  check((await scrollState(page)).atBottom, 'the new reply is out of view');
}

async function cardDuringBackoff(open) {
  const { page, fx, context, publish } = await openCardTimeline(open, true);
  await pauseClock(context, page);
  fx.fail.set('/api/history', { mode: 'hold', times: 1 });
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await until('held history and settled list', async () => fx.held.length === 1 && await page.evaluate(() => window.__yinzOpen === 1));
  const before = fx.count('/api/history');
  const update = async (revision) => {
    publish(revision);
    await domClick(page, '#list-refresh');
    await textUntil(page, '.agent-reply', `Message ${revision}`, 'card advances during outage');
    await context.clock.runFor(100);
  };
  await update(47);
  await fx.held.shift().fulfill({ status: 502, json: { error: { code: 'unavailable' } } });
  await until('history retry banner', () => exists(page, '#banner-offline'));
  await update(48);
  await context.clock.runFor(1800);
  check(await fetchCount(page, '/api/history') === before, 'a card update bypassed history backoff');
  await context.clock.runFor(100);
  await textUntil(page, '#timeline', 'Message 48', 'scheduled retry catches up after two seconds');
  check(fx.count('/api/history') === before + 1, 'more than one retry');
}

async function pagedCardReply(open) {
  const { page, fx, publish } = await openCardTimeline(open);
  await page.fill('#composer-input', 'Keep this draft');
  await page.locator('#timeline').evaluate(el => { el.scrollTop = el.querySelector('[data-key="e31"]').offsetTop; });
  await nextFrame(page);
  const anchor = await timelineAnchor(page);
  const cursors = [];
  await editHistory(page, fx, (reply, query) => {
    const after = Number(query.get('after_revision'));
    cursors.push(after);
    // Bounded delivery plus a separate chronological tail that doesn't include the late reply.
    const delivered = reply.events.slice(0, 30);
    const late = delivered.find(e => e.revision >= 131);
    if (late) Object.assign(late, { created_at_ms: 21 * 60000, time: time(21) });
    reply.events = delivered.concat(Array.from({ length: 30 }, (_, i) => runEvent(reply.run, 101 + i)));
    reply.navigation.received.after_revision = after + delivered.length;
  });
  publish(131);
  await domClick(page, '#list-refresh');
  await until('jump to the late reply', () => exists(page, '#timeline-reply'));
  check(cursors.join() === '47,77,107', `unexpected delivery cursors: ${cursors}`);
  await sameAnchor(page, anchor, 'late reply above the viewport');
  check(await activeId(page) === 'composer-input' && await valueOf(page, '#composer-input') === 'Keep this draft', 'delivery disturbed the draft');
  const place = await messagePlace(page, 'e131');
  check(place.top + place.height < 0, 'late reply did not sort above the viewport');
  await page.locator('#timeline-reply').press('Enter');
  await until('late reply visible and focused', async () => {
    const { top, view } = await messagePlace(page, 'e131');
    return top >= -1 && top < view && await exists(page, '[data-key="e131"]:focus');
  });
  check(!await exists(page, '#timeline-reply'), 'jump remained after reading the reply');
  await domClick(page, '#timeline-new');
  await until('ordinary jump still reaches the end', async () => (await scrollState(page)).atBottom);

  publish(132);
  fx.latest = 131;
  await domClick(page, '#list-refresh');
  await until('unchanged delivery cursor', () => cursors.length >= 4);
  await idle(page);
  await nextFrame(page);
  check(cursors.join() === '47,77,107,132', 'unchanged cursor triggered another read');

  // This time the chronological end stays at 130 and the reader is pinned there.
  fx.latest = 132;
  await fixturePoll(page, fx);
  await until('jump offered without a new chronological end', () => exists(page, '#timeline-reply'));
  check((await scrollState(page)).atBottom, 'an older timestamp moved the reader away from the end');
  await page.locator('#timeline-reply').press('Enter');
  check(await exists(page, '[data-key="e132"]:focus'), 'jump targeted the previous reply');
}

async function newMessages(open) {
  const { page, fx } = await open();
  await openDetail(page);
  await until('timeline pinned at the bottom', async () => (await scrollState(page)).atBottom);
  fx.latest = 46;
  await until('delivered message 46', () => exists(page, '#timeline [data-key="e46"]'));
  await nextFrame(page);
  check((await scrollState(page)).atBottom, 'pinned timeline did not stay at the bottom');
  check(!(await exists(page, '#timeline-new')), 'New messages shown while pinned');
  check(fx.log.some((e) => e.path === '/api/history' && e.query.get('after_revision') === '46'), 'delivery did not follow navigation.received');
  await page.evaluate(() => { const el = document.getElementById('timeline'); el.scrollTop = Math.max(0, el.scrollTop - 600); });
  await nextFrame(page);
  check(!(await scrollState(page)).atBottom, 'could not scroll up');
  const anchor = await page.evaluate(() => {
    const el = document.getElementById('timeline');
    const box = el.getBoundingClientRect();
    const n = [...el.querySelectorAll('[data-key]')].find((x) => x.getBoundingClientRect().bottom > box.top);
    return { key: n.getAttribute('data-key'), top: n.getBoundingClientRect().top };
  });
  await page.evaluate(() => {
    const el = document.getElementById('timeline');
    const native = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
    window.__yinzScrollWrites = 0;
    Object.defineProperty(el, 'scrollTop', {
      configurable: true,
      get() { return native.get.call(this); },
      set(v) { window.__yinzScrollWrites += 1; native.set.call(this, v); },
    });
  });
  // Two unchanged tail polls span more than two one-second age re-renders.
  await waitPolls(page, fx);
  const writes = await page.evaluate(() => {
    delete document.getElementById('timeline').scrollTop;
    return window.__yinzScrollWrites;
  });
  check(writes === 0, `the timeline wrote scrollTop ${writes} times while nothing changed`);
  fx.latest = 47;
  await until('New messages control', () => exists(page, '#timeline-new'));
  check(await exists(page, '#timeline [data-key="e47"]'), 'message 47 not rendered');
  const top = await page.evaluate((k) => document.querySelector(`#timeline [data-key="${k}"]`).getBoundingClientRect().top, anchor.key);
  check(Math.abs(top - anchor.top) <= 2, `new message moved the reading position (${Math.round(anchor.top)} -> ${Math.round(top)})`);
  await domClick(page, '#timeline-new');
  await until('jump to newest', async () => (await scrollState(page)).atBottom && !(await exists(page, '#timeline-new')));
}

async function hiddenForeground(open) {
  const { context, page } = await open({ clock: true });
  await openList(page);
  const hide = (hidden) => setDocumentHidden(page, hidden);
  await pauseClock(context, page);
  await idle(page);
  const c0 = await fetchCount(page, '/api/agents');
  await context.clock.runFor(3100);
  await until('one list poll after 3 s', async () => (await fetchCount(page, '/api/agents')) === c0 + 1);
  await idle(page);
  const hiddenAt = await hide(true);
  for (let i = 0; i < 6; i += 1) {
    await context.clock.runFor(10000);
    await idle(page);
  }
  check((await fetchCount(page, '/api/')) === hiddenAt, 'requests were made while hidden');
  const visibleAt = await hide(false);
  await until('immediate refresh on foreground', async () => (await fetchCount(page, '/api/')) === visibleAt + 1, 5000);
  await idle(page);

  // Detail: tail, usage and screen polling also stop while hidden.
  await context.clock.resume();
  await page.evaluate((h) => { location.hash = h; }, detailHash());
  await until('timeline events', () => exists(page, '#timeline .event'));
  await pauseClock(context, page);
  await idle(page);
  const detailHidden = await hide(true);
  for (let i = 0; i < 3; i += 1) {
    await context.clock.runFor(10000);
    await idle(page);
  }
  check((await fetchCount(page, '/api/')) === detailHidden, 'detail polled while hidden');
  const back = await hide(false);
  await until('detail refresh on foreground', async () => (await fetchCount(page, '/api/history')) > 0 && (await fetchCount(page, '/api/')) > back, 5000);
}

async function offlineRetryAfter(open) {
  const { context, page, fx } = await open({ clock: true });
  await openList(page);
  await pauseClock(context, page);
  await idle(page);
  const n = () => fetchCount(page, '/api/agents');
  // Replies arrive in real time, and the next delay starts when one does. So stop the
  // page clock right after each request, and let its reply arrive while time stands still.
  const nextRequest = async (path, min, max, what) => {
    const before = await fetchCount(page, path);
    let waited = 0;
    while (await fetchCount(page, path) === before) {
      check(waited < max, `${what}: no request within ${max} ms`);
      await context.clock.runFor(100);
      waited += 100;
    }
    check(waited >= min, `${what}: a request after ${waited} ms`);
    await idle(page);
    check(await fetchCount(page, path) === before + 1, `${what}: more than one request`);
  };
  fx.fail.set('/api/agents', { mode: 'abort', times: Infinity });
  await nextRequest('/api/agents', 0, 3100, 'poll after 3 s');
  await textUntil(page, '#list-offline', 'Offline', 'offline banner');
  check(await page.evaluate(() => document.querySelector('#main').classList.contains('is-stale')), 'stale list not marked');
  await nextRequest('/api/agents', 1900, 2100, 'first backoff retry at 2 s');
  await nextRequest('/api/agents', 3900, 4100, 'second backoff retry at 4 s');
  // Busy host with Retry-After: visible countdown, honoured by polls and manual refresh.
  fx.fail.set('/api/agents', { mode: 'reply', times: Infinity, status: 503, headers: { 'retry-after': '7' }, body: { error: { code: 'busy', message: `Host busy ${XSS(6)}` } } });
  await nextRequest('/api/agents', 7900, 8100, 'third backoff retry at 8 s');
  await textUntil(page, '#list-offline', /Retrying in 7s/, 'Retry-After countdown');
  check(((await textOf(page, '#list-offline')) || '').includes('Host busy <img'), 'server error message not shown as text');
  await noInjection(page);
  const c = await n();
  await domClick(page, '#list-refresh');
  await idle(page);
  check((await n()) === c, 'manual refresh ignored Retry-After');
  // The countdown re-renders on a one-second interval whose phase is arbitrary.
  await context.clock.runFor(2000);
  await textUntil(page, '#list-offline', /Retrying in [56]s/, 'countdown ticks');
  check((await n()) === c, 'a request during the countdown');
  fx.fail.delete('/api/agents');
  await nextRequest('/api/agents', 4900, 5100, 'request once Retry-After passed');
  await until('banner cleared after recovery', async () => !(await exists(page, '#list-offline')));
  // Detail tail read rate limited with Retry-After.
  await context.clock.resume();
  await page.evaluate((h) => { location.hash = h; }, detailHash());
  await until('timeline events', () => exists(page, '#timeline .event'));
  await pauseClock(context, page);
  await idle(page);
  fx.fail.set('/api/history', { mode: 'reply', times: Infinity, status: 429, headers: { 'retry-after': '5' }, body: { error: { code: 'rate_limited' } } });
  await nextRequest('/api/history', 0, 2100, 'tail poll');
  await textUntil(page, '#banner-offline', /Too many requests\. Retrying in 5s/, 'rate-limit banner');
  fx.fail.delete('/api/history');
  await nextRequest('/api/history', 4900, 5100, 'tail poll after Retry-After');
  await until('detail banner cleared', async () => !(await exists(page, '#banner-offline')));
}

async function draftAuthLoss(open) {
  const { page, fx } = await open();
  await openDetail(page);
  await disclosure(page, true);
  await until('enabled composer', () => page.evaluate(() => { const e = document.getElementById('composer-input'); return e && !e.disabled; }));
  // Network failure while drafting: stale banner, draft kept, no redirect.
  await page.focus('#composer-input');
  const draft = 'Draft kept across failures';
  await page.keyboard.type(draft);
  fx.fail.set('/api/history', { mode: 'abort', times: Infinity });
  await until('detail offline banner', async () => ((await textOf(page, '#banner-offline')) || '').includes('Offline'), 15000);
  check(pathOf(page) === '/' && (await valueOf(page, '#composer-input')) === draft, 'network failure lost the draft or left the page');
  fx.fail.delete('/api/history');
  await until('detail recovered', async () => !(await exists(page, '#banner-offline')), 40000);
  // Real auth loss while drafting.
  await revokeLive(page);
  await until('redirect to /login after revocation', () => pathOf(page) === '/login');
  await until('expired notice', async () => ((await textOf(page, '#login-status')) || '').includes('expired'));
  await signIn(page);
  await until('restored route', () => hashOf(page) === detailHash());
  await until('restored draft', async () => (await valueOf(page, '#composer-input')) === draft);
  await waitPolls(page, fx);
  check(fx.count('/api/agent/prompt') === 0, 'a prompt was sent without Send');
}

async function sendAuthLoss(open) {
  const { page, fx } = await open();
  await openDetail(page);
  await disclosure(page, true);
  await until('enabled composer', () => page.evaluate(() => { const e = document.getElementById('composer-input'); return e && !e.disabled; }));
  await page.focus('#composer-input');
  const draft = 'Prompt sent as auth ends';
  await page.keyboard.type(draft);
  fx.revokeOnPrompt = true;
  await domClick(page, '#composer-send');
  await until('redirect to /login', () => pathOf(page) === '/login');
  fx.revokeOnPrompt = false;
  await until('expired notice', async () => ((await textOf(page, '#login-status')) || '').includes('expired'));
  await signIn(page);
  await until('restored route', () => hashOf(page) === detailHash());
  await until('uncertain submission panel', () => exists(page, '#submission-unknown'));
  check(((await textOf(page, '#submission-unknown')) || '').includes('sign-in ended'), 'uncertain panel lacks the auth reason');
  check((await valueOf(page, '#composer-input')) === draft, 'draft not preserved');
  await waitPolls(page, fx);
  check(fx.count('/api/agent/prompt') === 1, `prompt resent automatically (${fx.count('/api/agent/prompt')} requests)`);
  await domClick(page, '#submission-retry');
  await until('explicit retry', () => fx.count('/api/agent/prompt') === 2);
  const [first, second] = fx.bodies('/api/agent/prompt');
  check(first.submission_id === second.submission_id && first.text === second.text && JSON.stringify(second.agent) === JSON.stringify(REF7), 'retry changed the submission');
  await until('retry resolved', async () => !(await exists(page, '#submission-unknown')) && (await valueOf(page, '#composer-input')) === '');
}

async function reloadRecovery(open) {
  const { page, fx } = await open();
  await openDetail(page);
  await disclosure(page, true);
  await until('enabled composer', () => page.evaluate(() => { const e = document.getElementById('composer-input'); return e && !e.disabled; }));
  await page.focus('#composer-input');
  await page.keyboard.type('Network drops this reply');
  fx.fail.set('/api/agent/prompt', { mode: 'abort', times: 1 });
  await domClick(page, '#composer-send');
  await until('uncertain after network failure', async () => ((await textOf(page, '#submission-unknown')) || '').includes('Cannot reach yinz'));
  await page.reload();
  await until('uncertain submission after reload', () => exists(page, '#submission-unknown'));
  await waitPolls(page, fx);
  check(fx.count('/api/agent/prompt') === 1, 'reload resent the prompt');
  await domClick(page, '#submission-retry');
  await until('explicit retry', () => fx.count('/api/agent/prompt') === 2);
  const [a, b] = fx.bodies('/api/agent/prompt');
  check(a.submission_id === b.submission_id && a.text === b.text, 'retry after reload changed the submission');
  await until('retry resolved', async () => !(await exists(page, '#submission-unknown')));
  // Reload while sending: the record survives as uncertain and is never replayed.
  await page.focus('#composer-input');
  await page.keyboard.type('Reload during send');
  fx.fail.set('/api/agent/prompt', { mode: 'hold', times: 1 });
  await domClick(page, '#composer-send');
  await until('sending state', () => exists(page, '#submission-sending'));
  await until('held prompt', () => fx.held.length === 1);
  await page.reload();
  fx.releaseHeld();
  // Firefox may settle the aborted fetch before unloading ("Cannot reach yinz"); otherwise the
  // rehydrated `sending` record says the page reloaded. Either way it is uncertain, not resent.
  await textUntil(page, '#submission-unknown', /^Outcome unknown.*(reloaded before the outcome|Cannot reach yinz)/, 'uncertain after reload during send');
  await waitPolls(page, fx);
  check(fx.count('/api/agent/prompt') === 3, 'reload during send replayed the prompt');
  await domClick(page, '#submission-discard');
  await until('discarded', async () => !(await exists(page, '#submission-unknown')));
  check(fx.count('/api/agent/prompt') === 3, 'discard sent a prompt');
  // A definite native rejection is shown as text.
  fx.prompt = 'rejected';
  await until('send enabled', () => page.evaluate(() => !document.getElementById('composer-send').disabled));
  await domClick(page, '#composer-send');
  await until('failed panel', async () => ((await textOf(page, '#submission-failed')) || '').includes('Refused <img'));
  await noInjection(page);
}

async function goneRetargetStored(open) {
  const { page, fx } = await open();
  await openDetail(page);
  await disclosure(page, true);
  fx.gone = true;
  await until('agent gone banner', () => exists(page, '#banner-agent-gone'));
  check(!(await exists(page, '#overflow-button')) && !(await exists(page, '#composer-input')), 'actions still offered for a gone agent');
  check(await page.evaluate(() => document.getElementById('tab-term').disabled), 'screen tab enabled for a gone agent');
  fx.gone = false;
  fx.retarget = true;
  await until('retarget banner', () => exists(page, '#banner-retargeted'), 15000);
  check(await page.getAttribute('#detail-information-toggle', 'aria-expanded') === 'true', 'retarget reset disclosure');
  await until('route follows the new run', () => hashOf(page).includes('run=run-7b'));
  await textUntil(page, '#timeline', 'Retargeted run message', 'new run content');
  check(!((await textOf(page, '#timeline')) || '').includes('Message 45'), 'old run events survived the retarget');
  fx.retarget = false;
  // Reopen the original run from Agents to browse its recorded lineage.
  await page.evaluate(() => { location.hash = '#/'; });
  await until('agent cards', () => exists(page, 'li.agent-card'));
  await page.evaluate((h) => { location.hash = h; }, detailHash('run-7', 'details'));
  await until('details panel', () => exists(page, '#details-previous'));
  await domClick(page, '#details-previous');
  await until('stored-run route', () => hashOf(page).includes('bind=0') && hashOf(page).includes('run=run-6'));
  await until('stored banner', () => exists(page, '#banner-stored'));
  await until('stored run content', async () => ((await textOf(page, '#timeline')) || '').includes('Stored run-6'));
  const reads = fx.log.filter((e) => e.path === '/api/history' && e.query.get('run') === 'run-6');
  check(reads.length && reads.every((e) => !e.query.has('agent')), 'stored-run browsing carried the live agent binding');
  check(!(await exists(page, '#composer-input')), 'composer offered for a stored run');
  await domClick(page, '#detail-back');
  await until('back to the details route', async () => hashOf(page) === detailHash('run-7', 'details') && exists(page, '#details-previous'));
}

async function backThroughHistory(open) {
  const { page } = await open();
  await openList(page);
  await domClick(page, 'li.agent-card[data-agent-id="live:dev:7"] a.agent-open');
  await until('detail opened from the list', () => exists(page, '#detail-back'));
  const opened = await page.evaluate(() => history.length);
  const detail = hashOf(page);
  await domClick(page, '#detail-back');
  const home = groupRoute('browser-check', 0);
  await until('back to the list', async () => hashOf(page) === home && await exists(page, 'li.agent-card'));
  const after = await page.evaluate(() => history.length);
  check(after === opened, `back added history entries (${opened} -> ${after})`);
  await page.evaluate(() => history.forward());
  await until('forward returns to the detail', async () => hashOf(page) === detail && exists(page, '#detail-back'));
  // A deep-linked detail has nothing of ours behind it: back replaces it with the list.
  await page.goto('about:blank');
  await page.goto(`${ORIGIN}/${detailHash()}`);
  await until('deep-linked detail', () => exists(page, '#detail-back'));
  const deep = await page.evaluate(() => history.length);
  await domClick(page, '#detail-back');
  await until('list after deep-link back', async () => hashOf(page) === home && await exists(page, 'li.agent-card'));
  const replaced = await page.evaluate(() => history.length);
  check(replaced === deep, `deep-link back changed history length (${deep} -> ${replaced})`);
}

async function workbenchGeometry(page, width, coarse, {
  confirm = false, waiting = 5, pushError = false, enlarged = false, distinctSignals = false,
  minPaneHeight = 1,
} = {}) {
  const geometry = await page.evaluate(() => {
    const bar = document.getElementById('workbench-bar');
    const box = bar.getBoundingClientRect();
    const insideRow = (rect) => rect.left >= box.left && rect.right <= box.right &&
      rect.top >= box.top && rect.bottom <= box.bottom;
    const visibleInRow = (element) => {
      const rect = element.getBoundingClientRect();
      const style = getComputedStyle(element);
      return rect.width > 1 && rect.height > 1 && insideRow(rect) &&
        style.visibility === 'visible' && style.clipPath === 'none';
    };
    const prompt = bar.querySelector('.workbench-confirm > span');
    const pane = (selector) => {
      const rect = document.querySelector(selector).getBoundingClientRect();
      return { top: rect.top, left: rect.left, right: rect.right, bottom: rect.bottom, height: rect.height };
    };
    const inspector = document.getElementById('detail-inspector');
    return {
      y: box.y, width: box.width, height: box.height,
      documentWidth: document.documentElement.scrollWidth,
      prompt: prompt && {
        name: prompt.parentElement.getAttribute('aria-label'),
        text: prompt.textContent,
        fits: visibleInRow(prompt),
      },
      cancelWidth: bar.querySelector('.workbench-confirm button:last-child')?.getBoundingClientRect().width,
      list: pane('.list-page'), detail: pane('.detail-page'), heightOfWindow: innerHeight,
      // At 1280px and wider the open Right Inspector column ends the row.
      inspector: inspector?.checkVisibility() ? pane('#detail-inspector') : null,
      fine: matchMedia('(pointer: fine)').matches, coarse: matchMedia('(pointer: coarse)').matches,
      buttons: [...bar.querySelectorAll('button')].map((button) => {
        const r = button.getBoundingClientRect();
        const svg = button.querySelector('svg');
        const icon = !!svg && visibleInRow(svg);
        const visibleText = [...button.children]
          .filter((child) => child instanceof HTMLElement && visibleInRow(child))
          .map((child) => child.innerText.trim()).join(' ');
        const label = visibleText || (icon && button.ariaLabel) || button.innerText.trim();
        return {
          id: button.id, label, visibleText, confirming: !!button.closest('.workbench-confirm'),
          icon, glyph: icon ? svg.querySelector('path').getAttribute('d') : null,
          width: r.width, height: r.height,
          fits: insideRow(r) &&
            (!svg?.getBoundingClientRect().width || icon) &&
            Math.abs((r.top + r.bottom) / 2 - (box.top + box.bottom) / 2) < 1 && button.scrollWidth <= button.clientWidth,
        };
      }),
    };
  });
  const target = coarse ? 44 : 30;
  const baseHeight = target + 10;
  const fitsHeight = confirm && enlarged ? geometry.height >= baseHeight : geometry.height === baseHeight;
  check(geometry.y === 0 && geometry.width === width && geometry.documentWidth === width && fitsHeight &&
    [geometry.list, geometry.detail, geometry.inspector].filter(Boolean).every((pane) =>
      pane.height >= minPaneHeight && Math.abs(pane.top - geometry.height) < 0.1 &&
      Math.abs(pane.bottom - geometry.heightOfWindow) < 0.1) &&
    (!geometry.inspector || Math.abs(geometry.inspector.left - geometry.detail.right) < 0.1) &&
    Math.abs((geometry.inspector ?? geometry.detail).right - width) < 0.1, `workbench row and body geometry at ${width}px: ${JSON.stringify(geometry)}`);
  check(geometry.fine !== coarse && geometry.coarse === coarse, 'Firefox did not emulate the requested pointer type');
  const iconFor = (id) => geometry.buttons.some((button) => button.id === id && button.icon);
  const expected = enlarged >= 26
    ? [iconFor('list-refresh') ? 'Refresh' : '↻', iconFor('start-agent') ? 'Start agent' : 'Start',
      'Siri', 'Log out']
    : [enlarged ? '↻' : 'Refresh', '+ Start agent', enlarged ? 'Siri' : 'Siri ▾', 'Log out'];
  expected.push(...(confirm ? ['Yes', 'Cancel'] : ['Log out all']));
  if (pushError) expected.push(iconFor('list-refresh') ? 'Push error details' : '!');
  const labels = geometry.buttons.map((item) => item.label);
  const next = geometry.buttons.find(({ id }) => id === 'list-next-waiting');
  const nextName = `${waiting} need you. Next waiting agent`;
  const nextLabel = enlarged >= 26 ? `${waiting} →` : `${waiting} need you · Next`;
  const nextMatches = next?.icon ? [String(waiting), nextName].includes(next.label) : next?.label === nextLabel;
  check(expected.every((label) => labels.includes(label)) &&
    geometry.buttons.length === expected.length + 3 && nextMatches &&
    geometry.buttons.some(({ id, label }) => id === 'workbench-push' && label.includes('Push')) &&
    geometry.buttons.some(({ id }) => id === 'workbench-connection'),
  `workbench buttons differ from expected: ${labels.join(', ')}`);
  if (enlarged) check(await page.getByRole('button', { name: 'Start agent', exact: true }).isVisible() &&
    await page.getByRole('button', { name: 'Log out', exact: true }).isVisible() &&
    await page.getByRole('button', { name: nextName, exact: true }).isVisible(),
  'the Start, Log out or Next command lost its accessible name');
  check(geometry.buttons.every((button) => button.fits && button.width >= target &&
    (enlarged && button.confirming ? button.height >= target : button.height === target)),
    `a command clipped, wrapped or missed its target size: ${JSON.stringify(geometry.buttons)}`);
  if (confirm) {
    check(geometry.prompt?.name === 'Revoke all?' && geometry.prompt.text === 'Revoke all?' && geometry.prompt.fits,
      `the revocation prompt is missing or clipped: ${JSON.stringify(geometry.prompt)}`);
    const answers = geometry.buttons.filter((button) => button.confirming).map((button) => button.visibleText);
    check(answers.join(', ') === 'Yes, Cancel', `confirmation answers are missing or clipped: ${answers}`);
    if (enlarged) check(geometry.cancelWidth >= enlarged * 3,
      `Firefox did not render the enlarged command text (Cancel: ${geometry.cancelWidth}px)`);
  }
  if (distinctSignals) {
    const commands = ['workbench-connection', 'list-refresh', 'workbench-push'];
    const glyphs = commands.map((id) => geometry.buttons.find((button) => button.id === id)?.glyph);
    check(glyphs.every(Boolean) && new Set(glyphs).size === commands.length,
      `Agents status, Refresh and Push need distinct visible icons: ${JSON.stringify(glyphs)}`);
  }
}

async function workbenchCommands(open, coarse) {
  const { context, page, fx } = await open({ viewport: { width: 1100, height: 720 }, hasTouch: coarse, clock: true });
  const title = 'Workbench for a very long configured application title'.padEnd(64, '!');
  fx.session = 'Serving session with a long identifier '.repeat(4);
  const peer = { session: 'reviews', current_session: false, tab_group: { id: 4, name: 'Reviews' } };
  const first = row(fx, 'live:peer:1', 'waiting', { ...peer, detail_id: peerSelector('a') });
  const second = row(fx, 'live:peer:2', 'waiting', { ...peer, detail_id: peerSelector('b') });
  const local = row(fx, AGENT_ID, 'waiting', { session: fx.session });
  const filler = Array.from({ length: 18 }, (_, i) => row(fx, `live:peer:${20 + i}`, 'idle', peer));
  fx.rows = [first, ...filler, second, local];
  fx.counts = { waiting: 5 };
  await page.addInitScript(({ title, coarse }) => {
    Object.defineProperty(window, 'PushManager', { value: undefined });
    if (coarse) {
      Object.defineProperty(navigator, 'platform', { value: 'MacIntel' });
      Object.defineProperty(navigator, 'maxTouchPoints', { value: 5 });
    }
    document.addEventListener('readystatechange', () => {
      const node = document.getElementById('yinz-config');
      if (document.readyState !== 'interactive' || !node) return;
      const config = JSON.parse(node.textContent);
      // Advancing the clock for Agents backoff should not also burst Term and
      // history reads against the fixture's native bearer check.
      node.textContent = JSON.stringify({ ...config, title,
        poll: { list_ms: 600000, screen_ms: 600000, tail_ms: 600000, usage_ms: 600000 } });
    });
  }, { title, coarse });
  await openApp(page, groupRoute('reviews', 4));
  await expectSelection(page, first, 'term');
  check(await page.locator('.workbench-title').getAttribute('title') === title &&
    await textOf(page, '.workbench-session') === fx.session, 'command metadata lost the configured title or serving session');
  const guidance = coarse ? 'Share → Add to Home Screen' : 'does not support push';
  await textUntil(page, '#workbench-push-status', guidance, 'accessible unsupported Push feedback');
  const pushHelp = page.getByRole('button', { name: 'Push unavailable' });
  const pushDetails = page.locator('#workbench-push-details');
  await pushHelp.focus();
  await page.keyboard.press('Enter');
  await pushDetails.waitFor({ state: 'visible' });
  check((await pushDetails.innerText()).includes(guidance) && await pushHelp.getAttribute('aria-expanded') === 'true',
    'keyboard activation did not expose Push setup guidance');
  await page.keyboard.press('Escape');
  await pushDetails.waitFor({ state: 'detached' });
  check(await activeId(page) === 'workbench-push', 'Escape did not return to Push setup');
  if (coarse) {
    await pushHelp.tap();
    await pushDetails.waitFor({ state: 'visible' });
    check((await pushDetails.innerText()).includes(guidance), 'tap did not expose the Home Screen instructions');
    await page.tap('#list-refresh');
    await pushDetails.waitFor({ state: 'detached' });
  }
  check(!await exists(page, '#list-header') && fx.count('/api/push', 'POST') === 0,
    'unsupported Push guidance exposed the previous menu or sent a Push request');

  await workbenchGeometry(page, 1100, coarse);
  await page.click('#logout-all');
  await until('confirmation focuses Cancel', () => page.locator('.workbench-confirm button:last-child').evaluate((el) => el === document.activeElement));
  await workbenchGeometry(page, 1100, coarse, { confirm: true });
  await page.keyboard.press('Escape');
  await until('Cancel returns focus', () => activeId(page).then((id) => id === 'logout-all'));
  check(await fetchCount(page, '/api/logout-all', 'POST') === 0, 'opening and closing confirmation revoked a sign-in');

  if (coarse) return;
  await page.setViewportSize({ width: 1280, height: 720 });
  await workbenchGeometry(page, 1280, false);
  await page.click('#logout-all');
  await workbenchGeometry(page, 1280, false, { confirm: true });
  await page.getByRole('button', { name: 'Cancel' }).click();
  const next = page.locator('#list-next-waiting');
  // The preview already shows the first waiting agent.
  for (const target of [second, local, first]) {
    await next.focus();
    await page.keyboard.press('Enter');
    const card = page.locator(`${cardSelector(target.id)} .agent-open-area`);
    await until(`global Next reveals ${target.id}`, () => focusedListCardVisible(card));
    await expectSelection(page, target, 'term');
  }
  await switchGroup(page, 'reviews', 4);
  await page.setViewportSize({ width: 1100, height: 720 });
  await pauseClock(context, page);
  await idle(page);
  const before = fx.count('/api/agents');
  fx.fail.set('/api/agents', { mode: 'reply', times: 1, status: 503, headers: { 'retry-after': '20' },
    body: { error: { code: 'busy', message: 'Agents retry fixture: ' + 'extended server explanation '.repeat(8) } } });
  await domClick(page, '#list-refresh');
  await textUntil(page, '#workbench-connection', 'Retrying in 20s', 'compact Retry-After countdown');
  await textUntil(page, '#list-offline', 'extended server explanation', 'full error visible in the list');
  await page.locator('.split-view > .list-page').evaluate((el) => { el.scrollTop = 550; });
  await page.focus('#workbench-connection');
  await page.keyboard.press('Enter');
  await textUntil(page, '#workbench-metadata', 'extended server explanation', 'detailed error in the status disclosure');
  for (const id of ['workbench-metadata', 'list-refresh', 'list-next-waiting']) {
    await page.keyboard.press('Tab');
    check(await activeId(page) === id, `keyboard focus did not advance to ${id}`);
  }
  await page.keyboard.press('Enter');
  const nextCard = page.locator(`${cardSelector(second.id)} .agent-open-area`);
  await until('Next exposes the focused waiting card beneath the status disclosure', () => focusedListCardVisible(nextCard, true));
  // Next mounts a fresh detail. Let its effects read history and choose the
  // default tab while the clock is paused for the Retry-After check.
  await context.clock.runFor(100);
  await idle(page);
  await context.clock.runFor(100);
  await expectSelection(page, second, 'term');
  check(!await exists(page, '#workbench-metadata') && await page.getAttribute('.list-page', 'data-list-group') === JSON.stringify(['reviews', 4]),
    'same-group Next left the status disclosure open or changed the group');
  await domClick(page, '#logout-all');
  await workbenchGeometry(page, 1100, false, { confirm: true });
  await context.clock.runFor(4800);
  // The display ticks every second on its own phase. The request deadline below is exact.
  await textUntil(page, '#workbench-connection', /Retrying in 1[56]s/, 'command countdown updates');
  check(fx.count('/api/agents') === before + 1, 'status or resize issued a second Agents read');
  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  const requests = await fetchCount(page, '/api/agents');
  await context.clock.runFor(14999);
  check(await fetchCount(page, '/api/agents') === requests, 'Agents retried before Retry-After elapsed');
  await context.clock.runFor(1);
  await until('automatic retry is in flight', () => fx.held.length === 1);
  await textUntil(page, '#workbench-connection', 'Retrying…', 'active retry replaces the countdown');
  await domClick(page, '#workbench-connection');
  await textUntil(page, '#workbench-metadata', 'extended server explanation', 'error retained during the retry');
  await textUntil(page, '#workbench-metadata', 'Last updated', 'last update retained during the retry');
  await domClick(page, '#workbench-connection');
  await domClick(page, '#list-refresh');
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  await textUntil(page, '#workbench-connection', 'updated', 'shared Agents poll recovers');
  check(fx.count('/api/agents') === before + 2, 'retry issued more than one shared read');
  await page.keyboard.press('Escape');
  await context.clock.resume();
  fx.fail.set('/api/agents', { mode: 'reply', times: 1, status: 500,
    body: { error: { code: 'failed', message: 'Agents read failed in the fixture.' } } });
  await domClick(page, '#list-refresh');
  await textUntil(page, '#workbench-connection', 'Agents error', 'non-retry error in the command row');
  await textUntil(page, '#list-offline', 'Agents read failed in the fixture.', 'detailed error at pane level');
  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  const recovery = fx.count('/api/agents');
  await domClick(page, '#list-refresh');
  await until('manual recovery read in flight', () => fx.held.length === 1);
  await textUntil(page, '#workbench-connection', 'Refreshing…', 'manual recovery progress');
  await domClick(page, '#list-refresh');
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  await textUntil(page, '#workbench-connection', 'updated', 'manual refresh recovers the command row');
  check(fx.count('/api/agents') === recovery + 1, 'Refresh duplicated the active Agents read');
  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  await domClick(page, '#list-refresh');
  await until('manual read with fresh cached data is in flight', () => fx.held.length === 1);
  await textUntil(page, '#workbench-connection', 'Refreshing…', 'manual refresh acknowledges a read with cached data');
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  await textUntil(page, '#workbench-connection', 'updated', 'manual refresh with cached data completes');
  fx.rows = filler;
  await refreshFixture(page, fx, '/api/agents');
  check(!await next.count() && await page.locator('#workbench-bar .need-count').innerText() === '5 need you',
    'unopenable waiting agents lost their passive count');
  fx.counts = { waiting: 0 };
  await refreshFixture(page, fx, '/api/agents');
  await until('no count for empty attention', async () => !await exists(page, '#workbench-bar .need-count'));
}

async function workbenchSharedSheets(open) {
  const { page } = await open({ viewport: { width: 1100, height: 720 } });
  await openList(page);
  await page.focus('#start-agent');
  await page.keyboard.press('Enter');
  // The desktop inspector task becomes the modal sheet below 1100px.
  await page.locator('#task-start').waitFor();
  const sheet = page.locator('#task-start, #sheet-start');
  const provider = sheet.getByLabel('Provider');
  await provider.selectOption('codex');
  await sheet.getByLabel('Project').selectOption('Review');
  await sheet.getByLabel('Worktree').selectOption('new');
  const branch = sheet.getByLabel('Branch name');
  await branch.fill('keep-on-resize');
  await branch.focus();
  await page.setViewportSize({ width: 719, height: 720 });
  await page.locator('#list-header').waitFor();
  await page.locator('#sheet-start').waitFor();
  check(await branch.inputValue() === 'keep-on-resize' && await branch.evaluate((el) => el === document.activeElement),
    'resize discarded the start form or its keyboard focus');
  await page.keyboard.press('Escape');
  await until('start-sheet focus returns to the list', () => activeId(page).then((id) => id === 'main'));
  await page.click('#switch-group');
  const peer = page.locator('#sheet-groups').getByRole('link', { name: /Session peer/ });
  await peer.focus();
  const href = await peer.getAttribute('href');
  await page.setViewportSize({ width: 1100, height: 720 });
  await page.locator('#workbench-bar').waitFor();
  // Desktop has no picker: the matching Tab Groups panel link takes the focus.
  const panelLink = page.locator(`#tab-groups-panel a[href="${href}"]`);
  await until('entering desktop closes the picker and focuses the matching panel link', async () =>
    !await exists(page, '#sheet-groups') && await page.getByRole('dialog').count() === 0 &&
    await panelLink.evaluate((el) => el === document.activeElement));
  check(await page.evaluate(() => !document.body.classList.contains('scroll-locked')), 'the closed picker kept the scroll lock');
}

async function workbenchPush(open, enlarged = false) {
  const { context, page, fx } = await open({
    viewport: { width: 1100, height: 720 }, hasTouch: true, clock: true, systemFixtures: true,
  });
  if (enlarged >= 26) await useSlowPolling(page, {
    list_ms: 600000, screen_ms: 600000, tail_ms: 600000, usage_ms: 600000,
  });
  if (enlarged) {
    fx.session = 'Serving session with a long identifier '.repeat(4);
    fx.rows = [row(fx, AGENT_ID, 'waiting', { session: fx.session }),
      row(fx, 'live:peer:9', 'idle', { session: 'peer', current_session: false })];
    fx.counts = { waiting: 52 };
    await page.addInitScript(() => {
      document.addEventListener('readystatechange', () => {
        const node = document.getElementById('yinz-config');
        if (document.readyState !== 'interactive' || !node) return;
        node.textContent = JSON.stringify({ ...JSON.parse(node.textContent),
          title: 'Workbench for a very long configured application title'.padEnd(64, '!') });
      });
    });
  }
  await page.addInitScript(() => {
    let rejectRegistration, finishActivation;
    const stub = window.pushStub = { registrations: 0, reads: 0, denied: false, gestures: [], current: null };
    const subscription = {
      endpoint: 'https://example.invalid/push',
      options: {},
      toJSON() { return { endpoint: this.endpoint, keys: {} }; },
      async unsubscribe() { stub.current = null; },
    };
    const worker = { pushManager: {
      async getSubscription() {
        stub.reads += 1;
        if (stub.failNextRead) {
          stub.failNextRead = false;
          throw new DOMException('Subscription read interrupted.', 'AbortError');
        }
        const current = stub.current;
        if (stub.holdNextRead) {
          stub.holdNextRead = false;
          await new Promise((resolve) => { stub.finishRead = resolve; });
        }
        return current;
      },
      async subscribe() { return (stub.current = subscription); },
    } };
    Object.defineProperty(navigator, 'serviceWorker', { value: {
      register() {
        stub.registrations += 1;
        return stub.registrations === 1 ? new Promise((_, reject) => { rejectRegistration = reject; }) : Promise.resolve(worker);
      },
      ready: new Promise((resolve) => { finishActivation = () => resolve(worker); }),
    } });
    Object.defineProperty(window, 'PushManager', { value: function PushManager() {} });
    Object.defineProperty(window, 'Notification', { value: {
      permission: 'default',
      async requestPermission() {
        stub.gestures.push(navigator.userActivation.isActive);
        return (this.permission = stub.denied ? 'denied' : 'granted');
      },
    } });
    stub.failRegistration = () => rejectRegistration(new Error('Registration interrupted.'));
    stub.activate = finishActivation;
  });
  await openList(page);
  const push = page.locator('#workbench-push');
  const retryLabel = enlarged >= 26 ? 'Push ↻' : 'Retry Push';
  const retryPush = page.getByRole('button', { name: 'Retry Push', exact: true });
  await textUntil(page, '#workbench-push-status', 'Checking notifications', 'initial Push check in progress');
  check(await push.isDisabled(), 'initial Push check is actionable');
  await page.setViewportSize({ width: 719, height: 720 });
  await page.click('#menu-button');
  await textUntil(page, '#sheet-menu [aria-label="Session notifications"]', 'Checking notifications', 'same initial check in Menu');
  check(await page.evaluate(() => pushStub.registrations === 1 && pushStub.gestures.length === 0), 'opening Menu duplicated work or asked permission');
  if (enlarged) {
    await page.setViewportSize({ width: 1100, height: 720 });
    await page.locator('#workbench-bar').waitFor();
    await workbenchGeometry(page, 1100, true, { waiting: 52, enlarged, distinctSignals: enlarged >= 37 });
    check(!await exists(page, '#switch-group') && await page.locator('#tab-groups-panel').isVisible(),
      'desktop kept Switch group or hid the Tab Groups panel');
    await page.tap('#logout-all');
    await workbenchGeometry(page, 1100, true, { confirm: true, waiting: 52, enlarged });
    await page.evaluate(() => pushStub.failRegistration());
    await textUntil(page, '#workbench-push', retryLabel, 'failed check while confirmation is open');
    await workbenchGeometry(page, 1100, true, { confirm: true, waiting: 52, pushError: true, enlarged });
    const cancel = page.getByRole('button', { name: 'Cancel', exact: true });
    const cancelFocused = () => cancel.evaluate((button) => document.activeElement === button);
    check(await cancelFocused(), 'Push failure moved focus away from Cancel');
    if (enlarged >= 26) {
      await pauseClock(context, page);
      await idle(page);
      fx.fail.set('/api/agents', { mode: 'reply', times: 1, status: 503, headers: { 'retry-after': '20' },
        body: { error: { code: 'busy', message: 'Agents unavailable in the enlarged workbench fixture.' } } });
      await domClick(page, '#list-refresh');
      const status = page.getByRole('button', { name: 'Retry · Agents status details' });
      await status.waitFor({ state: 'visible' });
      await workbenchGeometry(page, 1100, true, { confirm: true, waiting: 52, pushError: true, enlarged,
        distinctSignals: enlarged >= 37 });
      check(await cancelFocused(), 'Agents retry moved focus away from Cancel');
      if (enlarged >= 48) {
        for (const width of enlarged === 48 ? [1280, 1340] : [1740, 1920]) {
          await page.setViewportSize({ width, height: 720 });
          await workbenchGeometry(page, width, true, { confirm: true, waiting: 52, pushError: true, enlarged });
          check(await cancelFocused(), 'resizing the enlarged command row moved focus away from Cancel');
        }
        await page.setViewportSize({ width: 1100, height: 720 });
        await workbenchGeometry(page, 1100, true, { confirm: true, waiting: 52, pushError: true, enlarged });
        check(await cancelFocused(), 'resizing the enlarged command row moved focus away from Cancel');
      }
      if (enlarged === 72) {
        for (const [height, minPaneHeight] of [[152, 44], [110, 20]]) {
          await page.setViewportSize({ width: 1100, height });
          await workbenchGeometry(page, 1100, true, { confirm: true, waiting: 52, pushError: true, enlarged, minPaneHeight });
          check(await cancelFocused(), 'shortening the viewport moved focus away from Cancel');
          check(await page.evaluate(() => document.scrollingElement.scrollHeight === innerHeight),
            'the enlarged confirmation changed the document into a scrollport');
        }
        await page.keyboard.press('Escape');
        await page.locator('.workbench-confirm').waitFor({ state: 'detached' });
        check(await activeId(page) === 'logout-all', 'Escape in the short workbench lost focus');
        await workbenchGeometry(page, 1100, true, { waiting: 52, pushError: true, enlarged });
        await page.keyboard.press('Enter');
        check(await cancelFocused(), 'reopening confirmation in the short workbench did not focus Cancel');
        check(await fetchCount(page, '/api/logout-all', 'POST') === 0, 'resizing with confirmation open revoked a sign-in');
        await page.setViewportSize({ width: 1100, height: 720 });
      }
      await status.tap();
      const metadata = page.locator('#workbench-metadata');
      await metadata.waitFor({ state: 'visible' });
      if (enlarged === 72) {
        await page.setViewportSize({ width: 1100, height: 320 });
        check(await metadata.evaluate((panel) => panel.getBoundingClientRect().bottom <= innerHeight),
          'Agents status details overflowed the viewport below the enlarged confirmation');
        await page.setViewportSize({ width: 1100, height: 720 });
      }
      const full = await metadata.innerText();
      check(full.includes('Workbench for a very long configured application title'.padEnd(64, '!')) &&
        full.includes(fx.session.trim()) && full.includes('Retrying in 20s') && full.includes('Last updated') &&
        full.includes('Agents unavailable in the enlarged workbench fixture.'), 'touch disclosure did not expose full metadata');
      await status.focus();
      await page.keyboard.press('Tab');
      check(await activeId(page) === 'workbench-metadata', 'the status details were outside the keyboard tab order');
      await page.keyboard.press('Escape');
      await metadata.waitFor({ state: 'detached' });
      check(await activeId(page) === 'workbench-connection' && await exists(page, '.workbench-confirm'),
        'dismissing metadata lost focus or the pending confirmation');
      await page.keyboard.press('Enter');
      await metadata.waitFor({ state: 'visible' });
      fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
      await context.clock.runFor(20000);
      await until('automatic retry at the enlarged font size', () => fx.held.length === 1);
      await page.getByRole('button', { name: 'Retry… · Agents status details' }).waitFor({ state: 'visible' });
      await workbenchGeometry(page, 1100, true, { confirm: true, waiting: 52, pushError: true, enlarged });
      await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
      await textUntil(page, '#workbench-metadata', 'Last updated', 'status details remain open after recovery');
      await context.clock.resume();
    }
    await cancel.tap();
    await workbenchGeometry(page, 1100, true, { waiting: 52, pushError: true, enlarged });
    check(await activeId(page) === 'logout-all' && await fetchCount(page, '/api/logout-all', 'POST') === 0,
      'cancelling confirmation must return focus without revoking any sign-in');
  } else {
    await page.evaluate(() => pushStub.failRegistration());
    await textUntil(page, '#sheet-menu [aria-label="Session notifications"] [role=status]', 'Registration interrupted.', 'registration failure');
    await page.setViewportSize({ width: 1100, height: 720 });
  }
  await retryPush.click();
  await textUntil(page, '#workbench-push', 'Push: Off', 'registration retry');
  check(await page.evaluate(() => pushStub.registrations === 2 && pushStub.gestures.length === 0), 'registration retry tried to enable Push');
  check(await page.evaluate(() => matchMedia('(pointer: coarse) and (hover: none)').matches), 'Push denial requires touch without hover');
  await page.evaluate(() => { pushStub.denied = true; });
  await push.tap();
  await textUntil(page, '#workbench-push-status', 'Notifications are blocked', 'denied Push permission');
  const errorButton = page.getByRole('button', { name: 'Push error details' });
  const errorDetails = page.locator('#workbench-push-details');
  await errorButton.tap();
  await errorDetails.waitFor({ state: 'visible' });
  check((await errorDetails.innerText()).includes('Allow notifications for Yinz in your device settings.'),
    'the touch disclosure did not expose the permission advice');
  await page.keyboard.press('Escape');
  await errorDetails.waitFor({ state: 'detached' });
  check(await errorButton.evaluate((button) => button === document.activeElement), 'Escape did not restore the Push error trigger');
  const readsBeforeDenialResume = await page.evaluate(() => pushStub.reads);
  await setDocumentHidden(page, true);
  await setDocumentHidden(page, false);
  await until('subscription read after returning with permission denied', async () =>
    await page.evaluate(() => pushStub.reads) > readsBeforeDenialResume && await push.isEnabled());
  await textUntil(page, '#workbench-push-status', 'Notifications are blocked', 'permission guidance survives resume');
  check(await errorButton.evaluate((button) => button === document.activeElement), 'permission denial resume lost keyboard focus');
  if (enlarged) {
    await page.evaluate(() => document.fonts.ready);
    await workbenchGeometry(page, 1100, true, { waiting: 52, pushError: true, enlarged });
    await page.tap('#logout-all');
    await workbenchGeometry(page, 1100, true, { confirm: true, waiting: 52, pushError: true, enlarged });
    await page.getByRole('button', { name: 'Cancel' }).tap();
  }
  await errorButton.focus();
  await setDocumentHidden(page, true);
  await page.evaluate(() => { pushStub.denied = false; Notification.permission = 'granted'; });
  await setDocumentHidden(page, false);
  await errorButton.waitFor({ state: 'detached' });
  await until('focus moves to Push when a browser settings change resolves the error', () =>
    activeId(page).then((id) => id === 'workbench-push'));
  check(await push.textContent() === 'Push: Off' && fx.count('/api/push', 'POST') === 0,
    'granting permission outside the app enabled Push without an explicit action');
  await push.click();
  await until('activation wait started', () => page.evaluate(() => pushStub.gestures.length === 2));
  await context.clock.fastForward(11000);
  await textUntil(page, '#workbench-push-status', 'worker did not start', 'activation timeout releases the toggle');
  await page.evaluate(() => pushStub.activate());
  fx.fail.set('/api/push', { mode: 'hold', times: 1, matches: (request) => request.method === 'POST' });
  await push.click();
  await until('Push registration write in flight', () => fx.held.length === 1);
  await page.setViewportSize({ width: 719, height: 720 });
  await page.click('#menu-button');
  await textUntil(page, '#sheet-menu [aria-label="Session notifications"]', 'Checking notifications', 'menu reuses pending mutation');
  await fx.held.shift().fulfill({ status: 200, json: {} });
  const notifications = page.locator('#sheet-menu [aria-label="Session notifications"]');
  await notifications.getByRole('button', { name: 'Disable notifications' }).waitFor();
  check(fx.count('/api/push', 'POST') === 1 && await page.evaluate(() =>
    pushStub.gestures.length === 3 && pushStub.gestures.every(Boolean)), 'Push duplicated work or lost its initiating gesture');
  await page.keyboard.press('Escape');
  await page.evaluate(() => { pushStub.current = null; });
  await page.click('#menu-button');
  await notifications.getByRole('button', { name: 'Enable notifications' }).waitFor();
  await page.setViewportSize({ width: 1100, height: 720 });
  await textUntil(page, '#workbench-push', 'Push: Off', 'menu reopen picked up external unsubscribe');
  const writesBeforeFailure = fx.count('/api/push', 'POST');
  fx.fail.set('/api/push', { mode: 'hold', times: 1, matches: (request) => request.method === 'POST' });
  await push.focus();
  await page.keyboard.press('Enter');
  await until('Push save is waiting for a reply', () => fx.held.length === 1);
  check(await push.isDisabled() && await activeId(page) === 'workbench-push', 'pending Push save lost keyboard focus');
  await page.keyboard.press('Enter');
  await page.keyboard.press('Tab');
  check(await activeId(page) === 'workbench-siri', 'pending Push save trapped Tab');
  await page.keyboard.press('Shift+Tab');
  check(await activeId(page) === 'workbench-push', 'pending Push was removed from the tab order');
  await fx.held.shift().fulfill({ status: 503, json: { error: { code: 'failed' } } });
  await textUntil(page, '#workbench-push-status', 'Could not save', 'Push mutation failure');
  check(await push.textContent() === 'Push: Off' && await activeId(page) === 'workbench-push' &&
    fx.count('/api/push', 'POST') === writesBeforeFailure + 1, 'failed Push save changed state, lost focus or duplicated a write');
  await page.keyboard.press('Enter');
  await textUntil(page, '#workbench-push', 'Push: On', 'Push mutation retry succeeds');

  async function recoverSubscriptionRead(subscribed, { manualRetry = false } = {}) {
    const posts = fx.count('/api/push', 'POST');
    const gestures = await page.evaluate(() => pushStub.gestures.length);
    await setDocumentHidden(page, true);
    await page.evaluate(() => { pushStub.failNextRead = true; });
    await setDocumentHidden(page, false);
    await textUntil(page, '#workbench-push-status', 'Subscription read interrupted.', 'desktop resume read failed');
    if (manualRetry) {
      check(await push.innerText() === retryLabel && await retryPush.count() === 1,
        'a failed subscription check must show the retry action');
      await textUntil(page, '#workbench-push-status', 'Push was last confirmed on.', 'retry retains the last confirmed state');
      await errorButton.tap();
      await textUntil(page, '#workbench-push-details', 'Push was last confirmed on.', 'touch exposes the last confirmed state');
      await page.keyboard.press('Escape');
      await errorDetails.waitFor({ state: 'detached' });
    } else {
      await errorButton.focus();
      await setDocumentHidden(page, true);
    }
    await page.evaluate((subscribed) => {
      if (!subscribed) pushStub.current = null;
      pushStub.holdNextRead = true;
      pushStub.finishRead = null;
    }, subscribed);
    if (manualRetry) await push.tap();
    else await setDocumentHidden(page, false);
    await until('the next desktop subscription read is held', () => page.evaluate(() => !!pushStub.finishRead));
    check(await push.isDisabled() && await errorButton.isVisible(), 'pending recovery lost the Push error or allowed a toggle');
    await page.evaluate(() => pushStub.finishRead());
    const label = subscribed ? 'Push: On' : 'Push: Off';
    await textUntil(page, '#workbench-push', label, 'desktop resume reconciles browser subscription');
    check(!await errorButton.count() && await push.getAttribute('aria-label') === null &&
      !(await textOf(page, '#workbench-push-status')), 'successful desktop resume retained the read error or retry action');
    check(await activeId(page) === 'workbench-push', 'recovering from a read error lost keyboard focus');
    check(fx.count('/api/push', 'POST') === posts && await page.evaluate(() => pushStub.gestures.length) === gestures,
      'subscription read recovery wrote a subscription or asked for permission');
  }

  await recoverSubscriptionRead(true);
  await recoverSubscriptionRead(true, { manualRetry: true });
  const beforeDisable = fx.count('/api/push', 'POST');
  await push.click();
  await textUntil(page, '#workbench-push', 'Push: Off', 'first click after read recovery disables Push');
  check(fx.count('/api/push', 'POST') === beforeDisable + 1 &&
    JSON.stringify(fx.bodies('/api/push').at(-1)) === JSON.stringify({ endpoint: 'https://example.invalid/push' }),
    'first click after read recovery did not remove the subscription');
  await push.click();
  await textUntil(page, '#workbench-push', 'Push: On', 'explicitly re-enable Push');

  const gestures = await page.evaluate(() => pushStub.gestures.length);
  await recoverSubscriptionRead(false);
  await push.tap();
  await textUntil(page, '#workbench-push', 'Push: On', 'first tap after read recovery enables Push');
  check(await page.evaluate((gestures) => !!pushStub.current && pushStub.gestures.length === gestures + 1 &&
    pushStub.gestures.at(-1), gestures), 'Push did not resubscribe from the tap');
  if (!enlarged) {
    await page.setViewportSize({ width: 1099, height: 720 });
    await page.locator('#list-header').waitFor();
    await setDocumentHidden(page, true);
    const beforeEntry = await page.evaluate(() => {
      pushStub.current = null;
      return { reads: pushStub.reads, gestures: pushStub.gestures.length };
    });
    const posts = fx.count('/api/push', 'POST');
    await setDocumentHidden(page, false);
    check(await page.evaluate(() => pushStub.reads) === beforeEntry.reads, 'visibility in split started a desktop read');
    await page.evaluate(() => { pushStub.holdNextRead = true; pushStub.finishRead = null; });
    await page.setViewportSize({ width: 1100, height: 720 });
    await until('desktop entry checks the current subscription', () => page.evaluate(() => !!pushStub.finishRead));
    check(await push.isDisabled(), 'desktop showed a stale actionable Push state during reconciliation');
    await page.evaluate(() => pushStub.finishRead());
    await textUntil(page, '#workbench-push', 'Push: Off', 'desktop entry notices the unsubscribe in split');
    check(fx.count('/api/push', 'POST') === posts && await page.evaluate(() => pushStub.gestures.length) === beforeEntry.gestures,
      'desktop entry wrote a subscription or asked for permission');
    await push.tap();
    await textUntil(page, '#workbench-push', 'Push: On', 'first tap after desktop entry enables Push');
    check(fx.count('/api/push', 'POST') === posts + 1 && await page.evaluate(() => !!pushStub.current && pushStub.gestures.at(-1)),
      'desktop toggle did not resubscribe on its first activation');

    // Reenter while a disable is pending. If the write fails after the browser
    // subscription has gone away, the queued read still needs to correct On.
    fx.fail.set('/api/push', { mode: 'hold', times: 1, matches: (request) => request.method === 'POST' });
    await push.click();
    await until('Push disable is waiting for a reply', () => fx.held.length === 1);
    await page.setViewportSize({ width: 1099, height: 720 });
    await page.locator('#list-header').waitFor();
    const readsBeforeWriteSettles = await page.evaluate(() => { pushStub.current = null; return pushStub.reads; });
    await page.setViewportSize({ width: 1100, height: 720 });
    await push.waitFor();
    check(await push.isDisabled() && await page.evaluate(() => pushStub.reads) === readsBeforeWriteSettles,
      'desktop entry overlapped the pending Push write');
    await fx.held.shift().fulfill({ status: 503, json: { error: { code: 'failed' } } });
    await textUntil(page, '#workbench-push', 'Push: Off', 'desktop entry checks after the write settles');
    await textUntil(page, '#workbench-push-status', 'Could not disable', 'the queued read preserves the mutation error');
    check(await page.evaluate(() => pushStub.reads) === readsBeforeWriteSettles + 1 && fx.count('/api/push', 'POST') === posts + 2,
      'the queued entry check did more than read the subscription once');
    await push.click();
    await textUntil(page, '#workbench-push', 'Push: On', 'Push can be enabled after a failed disable and desktop entry');

    // A desktop entry read can complete with the subscription it captured
    // before a different tab removed it.
    await page.setViewportSize({ width: 1099, height: 720 });
    await page.locator('#list-header').waitFor();
    const beforeOverlap = await page.evaluate(() => {
      pushStub.holdNextRead = true;
      pushStub.finishRead = null;
      return { reads: pushStub.reads, gestures: pushStub.gestures.length };
    });
    const postsBeforeOverlap = fx.count('/api/push', 'POST');
    await page.setViewportSize({ width: 1100, height: 720 });
    await until('desktop entry holds the captured subscription', () => page.evaluate(() => !!pushStub.finishRead));
    await setDocumentHidden(page, true);
    await page.evaluate(() => { pushStub.current = null; });
    await setDocumentHidden(page, false);
    check(await push.isDisabled() && await page.evaluate(() => pushStub.reads) === beforeOverlap.reads + 1,
      'visibility return overlapped the in-flight desktop entry read');
    await page.evaluate(() => pushStub.finishRead());
    await textUntil(page, '#workbench-push', 'Push: Off', 'queued visibility read notices the unsubscribe');
    check(fx.count('/api/push', 'POST') === postsBeforeOverlap && await page.evaluate((beforeOverlap) =>
      pushStub.gestures.length === beforeOverlap.gestures && pushStub.reads === beforeOverlap.reads + 2, beforeOverlap),
      'the queued visibility check did more than read the subscription once');
    await push.tap();
    await textUntil(page, '#workbench-push', 'Push: On', 'first tap after the queued read enables Push');
    check(fx.count('/api/push', 'POST') === postsBeforeOverlap + 1 && await page.evaluate((beforeOverlap) =>
      !!pushStub.current && pushStub.gestures.length === beforeOverlap.gestures + 1 && pushStub.gestures.at(-1), beforeOverlap),
      'the first tap did not restore the subscription with a user gesture');
  }
  await push.click();
  await textUntil(page, '#workbench-push', 'Push: Off', 'desktop Push can be disabled');
}

async function workbenchPushOwnership(open) {
  const { context, page: first, fx } = await open({
    viewport: { width: 1100, height: 720 }, systemFixtures: true,
  });
  await context.addInitScript(() => {
    const subscription = {
      toJSON() { return { endpoint: 'https://example.invalid/shared-push', keys: {} }; },
    };
    Object.defineProperty(navigator, 'serviceWorker', { value: {
      async register() {
        return { pushManager: {
          async getSubscription() {
            if (window.holdSubscriptionRead) await new Promise((resolve) => { window.finishSubscriptionRead = resolve; });
            return subscription;
          },
        } };
      },
    } });
    Object.defineProperty(window, 'PushManager', { value: function PushManager() {} });
    Object.defineProperty(window, 'Notification', { value: { permission: 'granted' } });
  });
  await openList(first);
  await textUntil(first, '#workbench-push', 'Push: On', 'first sign-in registers the shared subscription');
  await setDocumentHidden(first, true);
  const second = await context.newPage();
  await openList(second);
  await textUntil(second, '#workbench-push', 'Push: On', 'second sign-in registers the shared subscription');
  const writes = fx.bodies('/api/push');
  check(writes.length === 2 && writes.every((body) => body.endpoint === 'https://example.invalid/shared-push'),
    'expected two independent sign-ins to register the same browser endpoint');
  await first.evaluate(() => { window.holdSubscriptionRead = true; });
  await setDocumentHidden(first, false);
  await until('first tab rereads the shared subscription', () => first.evaluate(() => Boolean(window.finishSubscriptionRead)));
  await first.evaluate(() => window.finishSubscriptionRead());
  await textUntil(first, '#workbench-push', 'Push: On', 'first tab finishes its passive subscription read');
  check(fx.count('/api/push', 'POST') === 2, 'resuming the first sign-in wrote ownership of the shared endpoint again');
}

async function workbenchSiri(open) {
  const { page, fx } = await open({ viewport: { width: 1100, height: 720 }, systemFixtures: true });
  fx.rows = [row(fx, AGENT_ID, 'busy'), ...Array.from({ length: 15 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle'))];
  await openList(page);
  await textUntil(page, '#timeline', 'Message 45', 'implicit timeline');
  const siri = page.locator('#workbench-siri');
  const panel = page.locator('#workbench-siri-panel');
  const install = panel.getByRole('link', { name: 'Install Talk to Yinz' });
  const create = panel.getByRole('button', { name: 'Create pairing link' });
  const renew = panel.getByRole('button', { name: 'Renew pairing link' });
  const revoke = panel.getByRole('button', { name: 'Revoke Siri access' });
  await siri.focus();
  await page.keyboard.press('Enter');
  check(await siri.getAttribute('aria-expanded') === 'true' &&
    await install.getAttribute('href') === '/static/talk-to-yinz.shortcut' &&
    await install.evaluate((el) => el === document.activeElement), 'Siri disclosure or keyboard entry is missing');
  check(!await exists(page, '.sheet-backdrop, body.scroll-locked'), 'Siri locked or darkened the workbench');
  const scrolled = await page.evaluate(() => {
    const list = document.querySelector('.list-page');
    const timeline = document.getElementById('timeline');
    const oldTimeline = timeline.scrollTop;
    list.scrollTop = 640;
    timeline.scrollTop = 0;
    return list.scrollTop === 640 && oldTimeline > 0 && timeline.scrollTop === 0 &&
      document.getElementById('workbench-bar').getBoundingClientRect().top === 0;
  });
  check(scrolled, 'Siri prevented independent pane scrolling or moved the bar');

  await create.click();
  const pairing = panel.getByRole('link', { name: 'Pair this phone' });
  const link = new URL(await pairing.getAttribute('href'));
  check(link.protocol === 'shortcuts:' &&
    JSON.parse(link.searchParams.get('text')).origin === ORIGIN &&
    JSON.parse(link.searchParams.get('text')).code === '0123456789abcdef0123456789abcdef', 'Siri pairing link is malformed');
  fx.fail.set('/api/siri/code', { mode: 'reply', times: 1, status: 200, body: {} });
  await renew.click();
  await textUntil(page, '#workbench-siri-panel [role=status]', /response|reply/i, 'malformed pairing response shown in place');
  check(!await pairing.count(), 'malformed Siri code produced a link');

  fx.fail.set('/api/siri/code', { mode: 'hold', times: 1 });
  const codesBefore = fx.count('/api/siri/code', 'POST');
  await create.focus();
  await page.keyboard.press('Enter');
  await until('pairing request is waiting for a reply', () => fx.held.length === 1);
  check(await create.isDisabled() && await create.evaluate((el) => el === document.activeElement),
    'the pending pairing action lost keyboard focus');
  await page.keyboard.press('Enter');
  await fx.held.shift().fulfill({ status: 503, json: { error: { code: 'busy', message: 'Pairing unavailable.' } } });
  await textUntil(page, '#workbench-siri-panel [role=status]', 'Pairing unavailable.', 'pairing error shown in place');
  check(fx.count('/api/siri/code', 'POST') === codesBefore + 1 &&
    await create.evaluate((el) => el === document.activeElement), 'pairing failure prevented a focused retry or duplicated a request');
  await page.keyboard.press('Enter');
  await pairing.waitFor();

  fx.fail.set('/api/siri/revoke', { mode: 'hold', times: 1 });
  await revoke.focus();
  await page.keyboard.press('Enter');
  await until('revoke is waiting for a reply', () => fx.held.length === 1);
  check(await revoke.isDisabled() && await revoke.evaluate((el) => el === document.activeElement),
    'the pending revoke action lost keyboard focus');
  await page.keyboard.press('Tab');
  check(await activeId(page) === 'logout', 'a pending Siri request trapped Tab');
  await fx.held.shift().fulfill({ status: 503, json: { error: { code: 'busy', message: 'Revoke unavailable.' } } });
  await textUntil(page, '#workbench-siri-panel [role=status]', 'Revoke unavailable.', 'revoke error shown in place');
  check(await activeId(page) === 'logout', 'the revoke error stole focus after Tab left Siri');

  fx.fail.set('/api/siri/revoke', { mode: 'hold', times: 1 });
  await revoke.click();
  await until('revoke mutation is in flight', () => fx.held.length === 1);
  await page.keyboard.press('Escape');
  await until('Escape closes Siri and restores the trigger', async () => !await panel.count() && await activeId(page) === 'workbench-siri');
  await page.keyboard.press('Enter');
  check(await create.isDisabled(), 'reopening allowed a second concurrent Siri mutation');
  await fx.held.shift().fulfill({ status: 200, json: {} });
  await until('Siri unlocks after the earlier write', async () => !await create.isDisabled());
  check(!await textOf(page, '#workbench-siri-panel [role=status]'), 'dismissed Siri operation wrote into a new disclosure');
  await revoke.click();
  await textUntil(page, '#workbench-siri-panel [role=status]', 'Siri access revoked', 'revoke success feedback');
  await revoke.focus();
  await page.keyboard.press('Tab');
  check(await activeId(page) === 'logout', 'Tab from Siri could not reach the next command');
  await tabUntil(page, 'start-agent', { shift: true });
  await page.keyboard.press('Enter');
  await page.locator('#task-start').waitFor();
  check(!await panel.count(), 'keyboard opening the Start task left an active Siri disclosure');
  check(!await exists(page, '.sheet-layer'), 'Start opened a modal sheet at 1100px');
  await page.keyboard.press('Escape');
  await until('one Escape cancelled the Start task', async () => !await exists(page, '#task-start') && await activeId(page) === 'start-agent');
  await siri.click();
  await page.focus('#toolbar-move');
  await page.keyboard.press('Enter');
  await page.locator('#task-move').waitFor();
  check(!await panel.count(), 'keyboard opening the Move task left an active Siri disclosure');
  await page.keyboard.press('Escape');
  await until('one Escape cancelled the Move task', async () => !await exists(page, '#task-move') && await activeId(page) === 'toolbar-move');
  await setInspector(page, false);
  // The Siri popover covers the left of the center tablist; show Timeline first,
  // then click a point of the Term tab it leaves uncovered.
  await page.click('#tab-timeline');
  await page.locator('#panel-timeline').waitFor();
  await siri.click();
  const uncovered = await page.evaluate(() => {
    const tab = document.getElementById('tab-term');
    const box = tab.getBoundingClientRect();
    const y = box.top + box.height / 2;
    for (let x = box.left + 6; x < box.right - 6; x += 4) {
      if (tab.contains(document.elementFromPoint(x, y))) return { x: x - box.left, y: box.height / 2 };
    }
    return null;
  });
  check(uncovered, 'the Siri popover covers the whole Term tab');
  await page.click('#tab-term', { position: uncovered });
  await until('outside click closes Siri and opens the clicked detail tab', async () => !await panel.count() && await exists(page, '#panel-term'));
  check(await activeId(page) === 'tab-term', 'Siri dismissal stole the outside click focus');
  await siri.click();
  await page.setViewportSize({ width: 719, height: 720 });
  await page.locator('#detail-back').waitFor();
  await page.setViewportSize({ width: 1100, height: 720 });
  await siri.waitFor();
  check(!await panel.count(), 'desktop Siri disclosure survived leaving its tier');
}

async function workbenchSiriShortViewport(open) {
  const { page, fx } = await open({ viewport: { width: 1100, height: 185 }, hasTouch: true });
  fx.rows = [row(fx, AGENT_ID, 'busy'), ...Array.from({ length: 15 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle'))];
  await openList(page);
  await textUntil(page, '#timeline', 'Message 45', 'implicit timeline');
  // The timeline opens at its newest message and keeps that position through layout
  // changes it has not measured yet, so a scroll made while the page still lays out is
  // undone. Scroll once the page is idle, until both panes keep their positions.
  await idle(page);
  let before = null;
  await until('short viewport panes keep their scroll positions', async () => {
    await page.evaluate(() => {
      document.querySelector('.list-page').scrollTop = 160;
      document.getElementById('timeline').scrollTop = 40;
    });
    await nextFrame(page);
    before = await page.evaluate(() => ({
      list: document.querySelector('.list-page').scrollTop, timeline: document.getElementById('timeline').scrollTop,
    }));
    return before.list === 160 && before.timeline === 40;
  });
  await page.locator('#workbench-siri').focus();
  await page.keyboard.press('Enter');
  const install = page.locator('#workbench-siri-panel').getByRole('link', { name: 'Install Talk to Yinz' });
  const focus = await install.evaluate((link) => {
    const panel = link.closest('#workbench-siri-panel');
    const viewport = panel.getBoundingClientRect();
    const box = link.getBoundingClientRect();
    const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
    return {
      active: document.activeElement === link,
      visible: box.top >= viewport.top + panel.clientTop &&
        box.bottom <= viewport.top + panel.clientTop + panel.clientHeight && link.contains(hit),
      link: [box.top, box.bottom],
      panel: [viewport.top, viewport.bottom],
      panelScroll: panel.scrollTop,
      list: document.querySelector('.list-page').scrollTop,
      timeline: document.getElementById('timeline').scrollTop,
      coarse: matchMedia('(pointer: coarse)').matches,
    };
  });
  check(focus.coarse && focus.active && focus.visible && focus.panelScroll > 0 &&
    focus.list === before.list && focus.timeline === before.timeline,
  `Siri did not reveal its focus inside the short popover: ${JSON.stringify(focus)}`);
  await page.keyboard.press('Escape');
  await until('Escape closes Siri and returns focus to its opener', async () =>
    !await exists(page, '#workbench-siri-panel') && await activeId(page) === 'workbench-siri');
}

async function workbenchLogout(open, transportError = false) {
  const { context, page, fx } = await open({ viewport: { width: 1100, height: 720 }, clock: !transportError });
  const other = transportError ? null : await open();
  if (other) await openList(other.page);
  await openApp(page, groupRoute('peer', 0), { remember: true });
  await page.locator(cardSelector('live:peer:9')).waitFor();
  const revoke = page.locator('#logout-all-confirm');
  const confirmation = page.locator('.workbench-confirm');
  let attempts = 0;
  const responses = [];
  let releaseResponse;
  const hold = new Promise((resolve) => { releaseResponse = resolve; });
  let releaseDirect;
  const holdDirect = new Promise((resolve) => { releaseDirect = resolve; });
  await page.route('**/api/logout-all', async (route) => {
    attempts += 1;
    if (transportError) {
      await route.abort('failed');
      return;
    }
    const response = await route.fetch();
    responses.push(response.status());
    await hold;
    await route.fulfill({ response });
  });
  try {
    if (!transportError) {
      for (const surface of ['#sheet-menu', '#sheet-siri', '#sheet-logout-all']) {
        await page.setViewportSize({ width: 719, height: 720 });
        await page.click('#menu-button');
        if (surface === '#sheet-siri') await page.getByRole('button', { name: 'Add to Siri' }).click();
        if (surface === '#sheet-logout-all') await page.click('#logout-all');
        await page.locator(surface).waitFor();
        await page.setViewportSize({ width: 1100, height: 720 });
        await until(`desktop releases ${surface}`, async () => !await exists(page, '.sheet-layer, body.scroll-locked'));
      }
      await page.click('#logout-all');
      await confirmation.getByRole('button', { name: 'Cancel' }).click();
      await page.click('#logout-all');
      await page.focus('#workbench-connection');
      await page.keyboard.press('Enter');
      const metadata = page.locator('#workbench-metadata');
      await metadata.waitFor();
      await tabUntil(page, 'logout-all-confirm');
      await page.keyboard.press('Escape');
      await until('Escape on Yes cancels and restores Log out all', async () =>
        !await confirmation.count() && await activeId(page) === 'logout-all');
      check(await metadata.isVisible(), 'Escape from confirmation dismissed the Agents status details');
      await page.keyboard.press('Enter');
      await confirmation.waitFor();
      check(attempts === 0, 'Enter after cancelling with Escape submitted logout');
      await page.keyboard.press('Escape');
      await page.click('#logout-all');
      await page.setViewportSize({ width: 1099, height: 720 });
      await page.locator('#list-header').waitFor();
      await page.setViewportSize({ width: 1100, height: 720 });
      await page.locator('#workbench-bar').waitFor();
      check(!await confirmation.count(), 'desktop confirmation returned after being abandoned');
      await page.click('#logout-all');
      await switchGroup(page, 'browser-check', 0);
      check(!await confirmation.count(), 'navigation kept a stale logout confirmation');
      fx.fail.set('/api/agent/keys', { mode: 'hold', times: 1 });
      await page.locator(cardSelector(AGENT_ID)).getByRole('button', { name: 'Key 1', exact: true }).click();
      await until('quick-key response held before sign-out', () => fx.held.length === 1);
    }
    await page.click('#logout-all');
    check(attempts === 0, 'opening, cancelling or abandoning logout confirmation issued a POST');
    await revoke.click();
    if (!transportError) {
      await until('native logout revoked the bearer before the response was delivered', () => responses.length === 1);
      check(responses[0] === 204, 'native logout-all did not confirm revocation');
      const progress = page.locator('#workbench-logout-progress');
      const liveStatus = page.locator('#logout-progress[role="status"]');
      await progress.waitFor({ state: 'visible' });
      check((await progress.innerText()).includes('Signing out on all devices') &&
        (await liveStatus.textContent()).includes('Signing out on all devices'),
      'pending logout lacks visible or announced progress');
      await fx.held.shift().fulfill({ status: 503, json: { error: { code: 'busy', message: 'Key reply unavailable.' } } });
      await textUntil(page, '#toast', 'Check the screen before trying again.', 'quick-key outcome remains visible during sign-out');
      await context.clock.fastForward(7000);
      check(await page.locator('#toast').evaluate((node) => node.classList.contains('toast-visible') &&
        getComputedStyle(node).clipPath === 'none') && await progress.isVisible(), 'sign-out hid agent action feedback');
      await until('sign-out progress receives focus', () => activeId(page).then((id) => id === 'workbench-logout-progress'));
      await page.keyboard.press('Escape');
      await page.keyboard.press('Enter');
      check(!await confirmation.count() && !await exists(page, '#logout-all, #logout') && attempts === 1,
        'submitted logout still offered a confirmation or repeated a request');
      for (const width of [1099, 719]) {
        await page.setViewportSize({ width, height: 720 });
        await page.locator('#list-header').waitFor();
        check(await liveStatus.evaluate((node) => node.classList.contains('toast-visible') &&
          getComputedStyle(node).clipPath === 'none'), 'resizing hid sign-out progress');
        await page.click('#menu-button');
        await page.locator('#sheet-menu').waitFor();
        check(!await exists(page, '#logout-all, #logout, #sheet-logout-all'), 'resizing re-enabled sign-out while pending');
        await page.keyboard.press('Escape');
      }
      await page.setViewportSize({ width: 1100, height: 720 });
      await progress.waitFor({ state: 'visible' });
      check(!await confirmation.count() && !await exists(page, '#logout-all, #logout') && attempts === 1,
        'returning to desktop restored an already submitted confirmation');
      const before = fx.count('/api/agents');
      const revoked = page.waitForResponse((response) => new URL(response.url()).pathname === '/api/agents' && response.status() === 401);
      await page.click('#list-refresh');
      await revoked;
      await until('revoked Agents read completes during logout', () => fx.count('/api/agents') > before);
      check(pathOf(page) === '/', 'a polling 401 stole the explicit logout result');
      releaseResponse();
    }
    await waitLogin(page);
    await textUntil(page, '#login-status', transportError ? 'server revocation is unconfirmed' : 'every device', 'explicit logout outcome');
    check(attempts === 1, 'explicit logout did not send exactly one request');
    const cleared = await tokenStores(page);
    check(!cleared.local && !cleared.session, 'desktop logout retained credentials');
    if (other) {
      // Ask the still-open session to check its bearer without racing a reload
      // against its own automatic redirect.
      await until('the other sign-in checks its bearer or reaches login', async () =>
        pathOf(other.page) === '/login' || domClick(other.page, '#list-refresh'));
      await waitLogin(other.page);
      await textUntil(other.page, '#login-status', 'revoked', 'the other sign-in received its revocation notice');
      await signIn(page);
      await until('sign-in restores the group after desktop logout', () => hashOf(page) === groupRoute('browser-check', 0));
      await waitForAppFont(page);
      let directAttempts = 0;
      const directResponses = [];
      await page.route('**/api/logout', async (route) => {
        directAttempts += 1;
        const response = await route.fetch();
        directResponses.push(response.status());
        await holdDirect;
        await route.fulfill({ response });
      });
      await page.focus('#logout');
      await page.keyboard.press('Enter');
      await until('native direct logout replied', () => directResponses.length === 1);
      check(directResponses[0] === 204, 'native direct logout did not revoke the current device');
      await textUntil(page, '#workbench-logout-progress', 'Signing out…', 'visible direct sign-out progress');
      await textUntil(page, '#logout-progress[role="status"]', 'Signing out…', 'announced direct sign-out progress');
      await until('direct sign-out progress receives focus', () => activeId(page).then((id) => id === 'workbench-logout-progress'));
      await page.keyboard.press('Enter');
      check(!await confirmation.count() && !await exists(page, '#logout-all, #logout') &&
        directAttempts === 1 && attempts === 1, 'direct logout exposed or submitted a competing command');
      releaseDirect();
      await waitLogin(page);
      await textUntil(page, '#login-status', 'Signed out.', 'desktop direct logout');
      await page.waitForLoadState('load');
    }
  } finally {
    releaseResponse();
    releaseDirect();
  }
}

async function workbenchExpiredLogout(open) {
  const { context, page } = await open({ viewport: { width: 1100, height: 720 } });
  const other = await open();
  await openList(other.page);
  await openApp(page, groupRoute('browser-check', 0), { remember: true });
  await page.locator('.agent-card').first().waitFor();
  const statuses = [];
  await page.route('**/api/logout-all', async (route) => {
    const authorization = await route.request().headerValue('authorization');
    const expired = await liveFetch(context, '/api/logout', 'POST', {
      authorization, 'content-type': 'application/json', origin: ORIGIN,
    }, '{}');
    const response = await route.fetch();
    statuses.push({ single: expired.status(), all: response.status() });
    await route.fulfill({ response });
  });
  await page.click('#logout-all');
  check(statuses.length === 0, 'opening confirmation contacted the server');
  await page.click('#logout-all-confirm');
  await waitLogin(page);
  await textUntil(page, '#login-status', 'server revocation is unconfirmed', 'explicit native 401 stays unconfirmed');
  check(JSON.stringify(statuses) === JSON.stringify([{ single: 204, all: 401 }]), 'expected exactly one native logout-all rejection');
  const cleared = await tokenStores(page);
  check(!cleared.local && !cleared.session, 'expired desktop logout retained credentials');
  await other.page.reload();
  await other.page.locator('.agent-card').first().waitFor();
}

async function logoutFlows(open) {
  const other = await open();
  await openList(other.page);
  const { page } = await open();
  await openApp(page, '#/', { remember: true });
  await until('agent cards', () => exists(page, 'li.agent-card'));
  await switchGroup(page, 'peer', 0);
  await page.evaluate(() => localStorage.setItem('yinz.web.v1.last-start', '{"kind":"codex","project":"Review","path":"/review"}'));
  await domClick(page, '#menu-button');
  await until('menu', () => exists(page, '#logout'));
  await domClick(page, '#logout');
  await waitLogin(page);
  await until('signed out notice', async () => ((await textOf(page, '#login-status')) || '').includes('Signed out.'));
  const cleared = await tokenStores(page);
  check(!cleared.local && !cleared.session, 'logout kept a token');
  check(await page.evaluate(() => localStorage.getItem('yinz.web.v1.last-start')) === null, 'logout kept the choices of the last start');
  check(await page.evaluate(() => localStorage.getItem('yinz.web.v1.last-view')) === null, 'logout kept the last view');
  await signIn(page, { remember: true });
  await until('sign-in returns to the group page', async () =>
    hashOf(page) === groupRoute('peer', 0) && await exists(page, cardSelector('live:peer:9')));
  await domClick(page, '#menu-button');
  await until('menu', () => exists(page, '#logout-all'));
  await domClick(page, '#logout-all');
  await until('logout-all confirmation', () => exists(page, '#sheet-logout-all'));
  await domClick(page, '#logout-all-confirm');
  await waitLogin(page);
  await until('everywhere notice', async () => ((await textOf(page, '#login-status')) || '').includes('every device'));
  // The other device's live session was revoked too.
  await other.page.reload();
  await waitLogin(other.page);
}

// ---------------------------------------------------------------------------------------
// Plugin sections (--suite=sections runs against the builtin app and an external plugin that
// registers eight sections; the default suite checks that the app without sections is unchanged).
// LIVE in the sections suite: /api/plugins/<id>/status and the plugin's frozen
// /static/plugins/<id>/ modules.

const SECTION_LABELS = ['Agents', 'Fixture', 'Broken fixture', 'Lab',
  ...[4, 5, 6, 7, 8].map((n) => `Fixture section with long name ${n}`)];
const ENCODED = encodeURIComponent('café ü');
const activeIs = (page, selector) => page.evaluate((s) => {
  const active = document.activeElement;
  return !!active && active !== document.body && active.matches(s);
}, selector);

async function navLabels(page, scope) {
  return page.evaluate((s) => [...document.querySelectorAll(`${s} .section-nav-item`)].map((n) => n.textContent), scope);
}

async function fixtureReady(page, path = '') {
  await until(`fixture section at ${JSON.stringify(path)}`, async () =>
    await textOf(page, '#fixture-path') === path && ((await textOf(page, '#fixture-status')) || '').startsWith('Signed in as '), 15000);
}

async function focusedOn(page, id, what) {
  await until(what, async () => await activeId(page) === id);
}

function longList(fx) {
  fx.rows = [row(fx, AGENT_ID, 'waiting'),
    ...Array.from({ length: 14 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'busy', { title: `Long list agent ${20 + i}` }))];
}

async function labRegistration(page) {
  return page.evaluate(() => JSON.parse(document.getElementById('yinz-config').textContent)
    .sections.find((section) => section.id === 'lab').registration);
}

function issueLink(registration, id) {
  return { id: 'issue', section: 'lab', registration, text: `#${id} · triaged`, badge: true, path: `issues/${id}` };
}

async function sectionsTimeline(open, width) {
  const { page, fx } = await open({ viewport: { width, height: 800 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  fx.live.state = 'busy';
  fx.rows = [row(fx, AGENT_ID, 'busy')];
  // Desktop opens a preview on the first list read. Prepare its mapping before that read.
  await openApp(page, '#/s/lab');
  await fixtureReady(page);
  const registration = await labRegistration(page);
  const labels = new Map([[8, 'Older note'], [22, '<b>Reviewed</b>']]);
  const timeline = events => ({
    run: 'run-7', links: [issueLink(registration, 3618)],
    notes: [{ id: 'issue', section: 'lab', registration, badge: true, versions: [...labels.values()],
      events: events.filter(e => labels.has(e.revision)).map(({ revision }) => ({ revision, text: labels.get(revision), version: labels.get(revision) })) }],
  });
  fx.timeline = timeline;
  await page.click('#fixture-timeline');
  const link = page.locator('.timeline-links a[href="#/s/lab/issues/3618"]');
  const note = revision => page.locator(`#timeline [data-key="e${revision}"] .timeline-note`);
  const order = () => page.locator('#timeline .timeline-item[data-key]').evaluateAll(nodes => nodes.map(n => n.dataset.key));
  const transcript = () => page.locator('#timeline .event-body').allTextContents();
  await link.waitFor();
  check((await note(22).textContent()).includes(labels.get(22)) && !await exists(page, '.timeline-note b'),
    'the note must be separate plain text');
  check(!await exists(page, '.event-body .timeline-note'), 'plugin note entered the transcript');
  await noHorizontalOverflow(page, 'Timeline link');
  if (width === 320) check((await link.boundingBox()).height >= 44, 'small Timeline link touch target');
  await page.click('#timeline-earlier');
  await note(8).waitFor();
  await focusedOn(page, 'tab-timeline', 'exhausted paging returns to Timeline');
  const before = await transcript();
  check(JSON.stringify(await order()) === JSON.stringify(Array.from({ length: 45 }, (_, i) => (i === 29 ? 't' : 'e') + (i + 1))),
    'paging changed event order');
  await note(8).evaluate(node => node.scrollIntoView({ block: 'center' }));
  await nextFrame(page);
  const anchor = await timelineAnchor(page);
  await link.focus();
  labels.set(46, 'Newest note');
  fx.latest = 46;
  await fixturePoll(page, fx);
  await note(46).waitFor();
  check(await isFocused(link) && await note(8).count() === 1 && await note(22).count() === 1,
    'delivery lost focus or earlier notes');
  await sameAnchor(page, anchor, 'newer annotated reply');
  check(JSON.stringify((await transcript()).slice(0, -1)) === JSON.stringify(before) &&
    (await order()).at(-1) === 'e46', 'delivery changed earlier messages');
  await page.keyboard.press('Enter');
  await fixtureReady(page, 'issues/3618');
  await holdResponse(page, '/api/history');
  await page.goBack();
  await waitForHeldResponse(page);
  check(!await exists(page, '.timeline-links, .timeline-note') && await exists(page, '#timeline [data-key="e8"]'),
    'Back must revalidate plugin data before showing it');
  await releaseResponse(page);
  await until('Back restores the run link', () => isFocused(link));
  await note(8).waitFor();
  await sameAnchor(page, anchor, 'Back from Timeline link');
  const messages = await transcript();
  fx.timeline = null;
  await fixturePoll(page, fx);
  await focusedOn(page, 'tab-timeline', 'unload falls back to the selected tab');
  check(!await exists(page, '.timeline-links, .timeline-note') &&
    JSON.stringify(await transcript()) === JSON.stringify(messages), 'unload changed the conversation');
  await sameAnchor(page, anchor, 'Timeline unload');
  fx.timeline = timeline;
  fx.retarget = true;
  await fixturePoll(page, fx);
  await textUntil(page, '#timeline', 'Retargeted run message 3', 'same pane replacement');
  check(!await exists(page, '.timeline-links, .timeline-note') && (await order()).join() === 'e1,e2,e3',
    'pane reuse inherited the old run display');
  check(!fx.count('/api/event'), 'Timeline decorations requested individual events');
}

async function sectionsAgentCard(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  fx.rows = [row(fx, AGENT_ID, 'busy')];
  await openList(page);
  const registration = await labRegistration(page);
  fx.rows[0].plugin_cards = [
    issueLink(registration, 3618),
    { id: 'note', section: 'lab', registration, text: '<img src="x">' + 'x'.repeat(100), badge: false },
  ];
  await fixturePoll(page, fx, '/api/agents');
  const home = hashOf(page);
  const main = page.locator('.agent-card > a.agent-open-area');
  const issue = page.getByRole('link', { name: '#3618 · triaged', exact: true });
  check(await issue.getAttribute('href') === '#/s/lab/issues/3618', 'wrong card route');
  check(await issue.evaluate((a) => !a.parentElement.closest('a') && a.getBoundingClientRect().height >= 44),
    'issue must have its own phone target');
  check(await exists(page, '.card-busy .state-busy'), 'issue replaced the agent state');
  check(await exists(page, '.card-sections > a.badge + span'), 'card changed the order of the mapped fields');
  await noHorizontalOverflow(page, 'phone agent card with a plugin link');
  await noInjection(page);
  await main.focus();
  await page.keyboard.press('Tab');
  check(await activeIs(page, '.card-sections a'), 'Tab did not reach the issue link');
  await page.keyboard.press('Enter');
  await fixtureReady(page, 'issues/3618');
  await focusedOn(page, 'section-main', 'card opens the section');
  await page.goBack();
  await until('Back to agent cards', async () => hashOf(page) === home && await issue.isVisible());
  await issue.click();
  await fixtureReady(page, 'issues/3618');
  await page.goBack();
  await until('Back from a tapped issue', async () => hashOf(page) === home && await main.isVisible());
  await main.click();
  await until('card opens the agent', async () => hashOf(page) === detailHash() && await exists(page, '#timeline .event'));
  await page.goBack();
  await until('Back from the agent', async () => hashOf(page) === home && await issue.isVisible());
}

async function sectionsAgentDetails(open, desktop) {
  const viewport = desktop ? { width: 1280, height: 800 } : { width: 320, height: 640 };
  const { page, fx } = await open({ viewport });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  const details = detailHash('run-7', 'details');
  await openApp(page, details);
  const panel = desktop ? '#inspector-panel-info' : '.details-panel';
  await page.locator(`${panel} #details-previous`).waitFor();
  await page.focus('#details-previous');
  await until('direct Details requests the list', () => fx.held.length === 1);
  check(desktop || !await exists(page, '.list-page'), 'phone Details mounted the list');
  const registrations = await page.evaluate(() => Object.fromEntries(
    JSON.parse(document.getElementById('yinz-config').textContent).sections.map(s => [s.id, s.registration])));
  const issue = issueLink(registrations.lab, 3618);
  const title = { ...issue, id: 'title', text: 'Fix login', badge: false, path: undefined };
  const assignees = { ...title, id: 'assignees', text: 'Assignees: Jo, Sam' };
  const other = { ...title, id: issue.id, section: 'fixture', registration: registrations.fixture, text: XSS(9) + 'x'.repeat(80) };
  const agent = row(fx, AGENT_ID, 'busy', { plugin_cards: [issue, title, assignees, other] });
  fx.rows = [agent];
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  const cards = page.locator(`${panel} .plugin-card`);
  const lab = cards.filter({ has: page.locator('summary', { hasText: 'Lab' }) });
  const link = lab.getByRole('link');
  await link.waitFor();
  await focusedOn(page, 'details-previous', 'late cards preserve focus on built-in controls');
  check(await cards.count() === 2 && (await cards.last().textContent()).includes(other.text), 'publishers shared a card');
  check((await lab.locator('.plugin-fields > *').allTextContents()).join('|') === '#3618 · triaged|Fix login|Assignees: Jo, Sam',
    'missing or reordered lab fields');
  check(await cards.evaluateAll(nodes => nodes.every(n => n.scrollWidth <= n.clientWidth)), 'plugin fields overflowed their cards');
  await noHorizontalOverflow(page, 'plugin details');
  await noInjection(page);

  await lab.locator('summary').press('Enter');
  check(!await link.isVisible(), 'Lab did not collapse');
  agent.plugin_cards = [issue, assignees, other];
  await fixturePoll(page, fx, '/api/agents');
  check(await activeIs(page, '.plugin-card summary') && !await link.isVisible(), 'refresh reopened or blurred Lab');
  const resume = async (path, moveFocus = false) => {
    await idle(page);
    await setDocumentHidden(page, true);
    await until('hidden cards withheld', async () => !await cards.count());
    await holdResponse(page, path);
    await setDocumentHidden(page, false);
    await waitForHeldResponse(page);
    check(!await cards.count(), 'resume exposed unconfirmed fields');
    if (moveFocus) await page.focus('#details-previous');
    await releaseResponse(page);
    await lab.waitFor();
  };
  await resume('/api/agents');
  check(await isFocused(lab.locator('summary')) && !await link.isVisible(), 'resume reopened or blurred Lab');
  await page.keyboard.press('Enter');
  await page.keyboard.press('Tab');
  check(await activeIs(page, '.plugin-card a'), 'Tab missed the section link');
  issue.text = '#3618 · assigned';
  await fixturePoll(page, fx, '/api/agents');
  check(await activeIs(page, '.plugin-card a') && await link.textContent() === issue.text &&
    !(await lab.textContent()).includes(title.text), 'refresh lost focus or retained missing fields');
  await resume('/api/history');
  check(await isFocused(link), 'resume lost the issue link');
  await resume('/api/agents', true);
  await focusedOn(page, 'details-previous', 'resume respects a new focus choice');
  await link.focus();
  await page.keyboard.press('Enter');
  await fixtureReady(page, 'issues/3618');
  await page.goBack();
  await link.waitFor();
  check(hashOf(page) === details && await isFocused(link), 'Back lost the details route or link focus');

  if (!desktop) {
    await page.click('#tab-timeline');
    await page.locator('#timeline .event').first().waitFor();
    await holdResponse(page, '/api/agents');
    await page.click('#tab-details');
    await waitForHeldResponse(page);
    check(!await cards.count(), 'returning to Details exposed the paused list');
    await releaseResponse(page);
    await link.waitFor();
  }

  await link.focus();
  agent.plugin_cards = [issueLink(registrations.lab, 495), assignees, other];
  await resume('/api/agents');
  check(await isFocused(lab.locator('summary')), 'resume focused a different issue in the same field');
  await link.focus();
  agent.plugin_cards = [assignees, other];
  await fixturePoll(page, fx, '/api/agents');
  check(await activeIs(page, '.plugin-card summary'), 'removing the link lost its card’s focus');
  agent.plugin_cards = [{ ...issue, registration: 'stale' }, other];
  await fixturePoll(page, fx, '/api/agents');
  check(await cards.count() === 1 && !await lab.count(), 'stale registration survived or hid another publisher');
  await focusedOn(page, desktop ? 'inspector-tab-info' : 'tab-details', 'removed card returns focus to the tab');
  agent.ref = REF7B;
  agent.plugin_cards = [issue];
  await fixturePoll(page, fx, '/api/agents');
  check(!await cards.count(), 'a replacement in the same pane supplied fields for the old agent');
  fx.live.ref = REF7B;
  await fixturePoll(page, fx);
  await link.waitFor();
  fx.fail.set('/api/agents', { mode: 'abort', times: 1 });
  await fixturePoll(page, fx, '/api/agents');
  check(!await cards.count(), 'a failed list left cached fields on screen');
  await fixturePoll(page, fx, '/api/agents');
  await link.waitFor();
  delete agent.plugin_cards;
  await fixturePoll(page, fx, '/api/agents');
  check(!await cards.count(), 'unload left an empty plugin card');
  agent.plugin_cards = [issue];
  await fixturePoll(page, fx, '/api/agents');
  await link.waitFor();
  await page.click('#details-previous');
  await until('previous run opens', () => hashOf(page).includes('run=run-6'));
  if (!desktop) await page.click('#tab-details');
  await page.locator('#details-latest').waitFor();
  check(!await cards.count(), 'archive inherited the live issue');
}

async function sectionsResumedVisits(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  const second = row(fx, 'live:dev:8', 'busy');
  fx.rows = [row(fx, AGENT_ID, 'busy'), second];
  const details = detailHash('run-7', 'details');
  await openApp(page, details);
  const registration = await labRegistration(page);
  fx.rows[0].plugin_cards = [issueLink(registration, 3618)];
  second.plugin_cards = [issueLink(registration, 495)];
  await fixturePoll(page, fx, '/api/agents');
  const link = page.locator('.plugin-card a');
  await link.waitFor();
  // A request already in flight when hidden cannot confirm the resumed page.
  await holdResponse(page, '/api/agents');
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await waitForHeldResponse(page);
  await setDocumentHidden(page, true);
  await until('old issue hidden', async () => !await link.count());
  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  await setDocumentHidden(page, false);
  await releaseResponse(page);
  await until('fresh read after the outstanding list reply', () => fx.held.length === 1);
  check(!await link.count(), 'a pre-pause response restored the link');
  await fx.held.shift().fulfill({ status: 200, json: agents(fx) });
  await link.waitFor();
  for (const widen of [false, true]) {
    await page.click('#tab-timeline');
    await page.locator('#timeline .event').first().waitFor();
    await holdResponse(page, '/api/agents');
    if (widen) {
      delete second.plugin_cards;
      await page.setViewportSize({ width: 1280, height: 800 });
      await waitForHeldResponse(page);
      await page.click(`${cardSelector(second.id)} .agent-open-area`);
      await textUntil(page, '#details', 'run-8', 'new inspector while list is held');
    } else {
      await page.evaluate(hash => { location.hash = hash; }, detailHash('', 'details'));
      await waitForHeldResponse(page);
      await until('Details fills in the run', () => hashOf(page) === details);
      await page.locator('#details-previous').waitFor();
    }
    check(!await exists(page, '.plugin-card'), 'remounted detail accepted a pre-pause issue');
    await releaseResponse(page);
    if (!widen) await link.waitFor();
  }
  check(!await exists(page, '.plugin-card'), 'removed issue returned after delivery');
}

async function sectionsInspectorHistory(open, width) {
  const { page, fx } = await open({ viewport: { width, height: 800 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  const preview = width === 1280;
  const second = row(fx, 'live:dev:8', 'busy');
  fx.rows = [row(fx, AGENT_ID, 'busy'), second];
  const home = preview ? groupRoute('browser-check', 0) : detailHash();
  await openApp(page, home);
  const registration = await labRegistration(page);
  fx.rows[0].plugin_cards = [issueLink(registration, 3618)];
  second.plugin_cards = [issueLink(registration, 495)];
  await fixturePoll(page, fx, '/api/agents');
  if (!preview) await page.click('#inspector-toggle');
  const link = page.locator('.plugin-card a[href="#/s/lab/issues/3618"]');
  await link.press('Enter');
  await fixtureReady(page, 'issues/3618');
  second.last_prompt_at_ms = 100;
  await page.goBack();
  await textUntil(page, '#details', 'run-7', 'Back reopens the original inspector');
  await link.waitFor();
  check(hashOf(page) === home && await isFocused(link) &&
    await exists(page, `${cardSelector(AGENT_ID)} .agent-open-area[aria-current="page"]`), 'Back lost the inspector origin');
  await page.keyboard.press('Enter');
  await fixtureReady(page, 'issues/3618');
  if (preview) {
    fx.rows = [second];
    await page.goBack();
    await textUntil(page, '#details', 'run-8', 'missing preview falls back to the available agent');
    await page.locator('.plugin-card a').waitFor();
    check(!await activeIs(page, '.plugin-card a'), 'Back focused the replacement issue');
  } else {
    await holdResponse(page, '/api/agents');
    await page.goBack();
    await waitForHeldResponse(page);
    await page.focus('#details-previous');
    await releaseResponse(page);
    await link.waitFor();
    await focusedOn(page, 'details-previous', 'Back respects focus moved during a slow read');
  }
}

async function sectionsCardHistory(open, desktop) {
  const viewport = desktop ? { width: 1280, height: 800 } : { width: 320, height: 640 };
  const { page, fx } = await open({ viewport });
  fx.rows = Array.from({ length: 23 }, (_, i) => row(fx, `live:dev:${20 + i}`, desktop && i >= 10 ? 'waiting' : 'busy'));
  await openList(page);
  const registration = await labRegistration(page);
  const first = fx.rows[16];
  const second = fx.rows[17];
  first.plugin_cards = [issueLink(registration, 3618)];
  second.plugin_cards = [issueLink(registration, 42)];
  await fixturePoll(page, fx, '/api/agents');
  if (desktop) await page.click('#list-filter-waiting');
  const link = page.locator(`${cardSelector(first.id)} .card-sections a`);
  await link.evaluate((el) => el.scrollIntoView({ block: 'center' }));
  await link.focus();
  check(await link.evaluate((el) => (el.closest('.split-view > .list-page') ?? document.scrollingElement).scrollTop > 100),
    'issue must be below the fold');
  await page.keyboard.press('Enter');
  await fixtureReady(page, 'issues/3618');
  // Wait for both font subsets before measuring, as in sectionsScrollReturn.
  await waitForAppFont(page);
  await waitForAppFont(page, 'U+100-10FFFF');
  await scrollSectionTo(page, 500);
  await nextFrame(page);
  await page.goBack();
  await until('Back restores focus to the visible issue', () => focusedListCardVisible(link));
  if (desktop) {
    check(await page.getAttribute('#list-filter-waiting', 'aria-pressed') === 'true' &&
      (await shownCards(page)).length === 13, 'Back lost the Waiting filter');
  } else {
    await page.keyboard.press('Tab');
    check(await activeIs(page, `${cardSelector(second.id)} .agent-open-area`), 'Tab restarted at the top of Agents');
  }
  await page.goForward();
  await fixtureReady(page, 'issues/3618');
  await nextFrame(page);
  const restored = await sectionScrollTop(page);
  check(Math.abs(restored - 500) < 2, `Forward restored the issue to ${restored} instead of 500`);
  await page.goBack();
  await until('Back restores the issue again', () => focusedListCardVisible(link));
  if (desktop) {
    await page.click(`${cardSelector(first.id)} .agent-open-area`);
    await until('agent detail beside the filtered list', () => hashOf(page).startsWith('#/a/'));
  }
  const nextLink = page.locator(`${cardSelector(second.id)} .card-sections a`);
  await nextLink.click();
  await fixtureReady(page, 'issues/42');
  check(await sectionScrollTop(page) === 0, 'a fresh issue inherited the list offset');
  await page.goBack();
  await until('Back to the tapped issue', () => focusedListCardVisible(nextLink));
  await page.keyboard.press('Enter');
  await fixtureReady(page, 'issues/42');
  check(await sectionScrollTop(page) === 0, 'keyboard activation inherited the list offset');
  delete second.plugin_cards;
  await page.goBack();
  await focusedOn(page, 'main', 'missing card link falls back to the list');

  // A new publisher claims the same ID and module URL while this tab still caches the first.
  const replacement = 'b'.repeat(32);
  first.plugin_cards = [issueLink(replacement, 495)];
  await fixturePoll(page, fx, '/api/agents');
  check(!await exists(page, '.card-sections'), 'a stale bootstrap exposed the new publisher’s issue');
  await page.addInitScript((registration) => {
    document.addEventListener('readystatechange', () => {
      const node = document.getElementById('yinz-config');
      if (document.readyState !== 'interactive' || !node) return;
      const config = JSON.parse(node.textContent);
      config.sections.find((section) => section.id === 'lab').registration = registration;
      node.textContent = JSON.stringify(config);
    });
  }, replacement);
  await page.reload();
  await page.locator('.card-sections').getByRole('link', { name: '#495 · triaged' }).click();
  await fixtureReady(page, 'issues/495');
}

async function sectionsPhoneNavigation(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 844 } });
  longList(fx);
  await openList(page);
  const home = hashOf(page);
  await page.evaluate(() => window.scrollTo(0, 400));
  const top = await page.evaluate(() => document.scrollingElement.scrollTop);
  check(top > 100, `the long list did not scroll (${top})`);
  await page.click('#menu-button');
  await sheetReady(page, 'sheet-menu', 'menu open');
  check(JSON.stringify(await navLabels(page, '#sheet-menu')) === JSON.stringify(SECTION_LABELS), 'menu does not list Agents then sections');
  check(await page.locator('#sheet-menu [data-section-home]').getAttribute('aria-current') === 'page', 'Agents is not current');
  await page.click('#sheet-menu [data-section-nav="fixture"]');
  await until('fixture section route', () => hashOf(page) === '#/s/fixture');
  await fixtureReady(page);
  await focusedOn(page, 'section-main', 'menu entry focuses the section');
  check(!await exists(page, '#sheet-menu'), 'menu stayed open after navigating');
  check(await page.title() === 'Fixture · yinz', `section title ${await page.title()}`);
  await page.keyboard.press('Tab');
  check(await activeId(page) === 'fixture-runs', 'Tab from the section did not reach the module');
  await noHorizontalOverflow(page, 'phone section');
  await touchTargets(page, 'phone section');

  await page.click('#fixture-runs');
  await fixtureReady(page, 'runs/42');
  check(hashOf(page) === '#/s/fixture/runs/42', `subpath hash ${hashOf(page)}`);
  check(await activeId(page) === 'fixture-runs', 'a subpath change moved focus');
  check(await textOf(page, '#fixture-mounts') === 'Mounted 1', 'a subpath change remounted the module');
  await page.click('#fixture-encoded');
  await fixtureReady(page, ENCODED);
  check(await page.evaluate(() => location.hash) === `#/s/fixture/${ENCODED}`, 'the browser re-encoded the section hash');
  check(await textOf(page, '#fixture-segments') === JSON.stringify(['café ü']), 'decoded segment differs');

  await page.goBack();
  await fixtureReady(page, 'runs/42');
  await page.goBack();
  await fixtureReady(page, '');
  await page.goBack();
  await until('Back returns to Agents', async () => hashOf(page) === home && await exists(page, 'li.agent-card'));
  await focusedOn(page, 'main', 'leaving a section focuses the list');
  await until('list scroll restored', async () => Math.abs(await page.evaluate(() => document.scrollingElement.scrollTop) - top) < 2);
  await page.goForward();
  await fixtureReady(page, '');
  await focusedOn(page, 'section-main', 'Forward into a section focuses it');
  await page.goForward();
  await fixtureReady(page, 'runs/42');
  await page.goForward();
  await fixtureReady(page, ENCODED);
  // Reload restores the exact stored path and moves no focus.
  await page.reload();
  await fixtureReady(page, ENCODED);
  check(await page.evaluate(() => document.activeElement === document.body), 'reload moved focus');
  await page.goBack();
  await fixtureReady(page, 'runs/42');
  await page.goBack();
  await fixtureReady(page, '');

  await page.click('#fixture-timeline');
  await until('Timeline opened from the section', async () => hashOf(page) === detailHash() && await exists(page, '#timeline .event'));
  check(await page.locator('#detail-back').getAttribute('aria-label') === 'Back to Fixture', 'detail Back does not name the section');
  await until('Timeline focuses its pane', () => activeIs(page, '.detail-page'));
  await page.click('#detail-back');
  await fixtureReady(page, '');
  await focusedOn(page, 'section-main', 'Back to the section focuses it');
  await page.click('#fixture-agents');
  await until('openAgents shows Agents', async () => hashOf(page) === home && await exists(page, 'li.agent-card'));
  await focusedOn(page, 'main', 'openAgents focuses the list');
  await page.goBack();
  await fixtureReady(page, '');
  await page.click('#section-back');
  await until('section Back returns to Agents', async () => hashOf(page) === home && await exists(page, 'li.agent-card'));
  await focusedOn(page, 'main', 'section Back focuses the list');
}

// A failed section shows a generic banner; its cause goes to the console.
const SECTION_FAILURE = /^yinz: section "[a-z0-9-]+" failed:/;
async function sectionFailureLogged(guard, id, what) {
  const prefix = `yinz: section "${id}" failed:`;
  const before = guard.seen.filter((text) => text.startsWith(prefix)).length;
  return () => until(`${what} reaches the console`, () => guard.seen.filter((text) => text.startsWith(prefix)).length > before);
}

async function sectionsPhoneLinksAndSignOut(open) {
  const { context, page, guard } = await open({ viewport: { width: 390, height: 844 } });
  guard.expect(SECTION_FAILURE);
  const deep = `#/s/fixture/${ENCODED}`;
  await openApp(page, deep, { remember: true });
  await fixtureReady(page, ENCODED);
  check(await page.evaluate(() => document.activeElement === document.body), 'a direct link moved focus');
  await page.click('#section-back');
  await until('direct-link Back replaces the entry with Agents', async () =>
    hashOf(page).startsWith('#/g/') && await exists(page, 'li.agent-card'));

  await page.goto(`${ORIGIN}/${deep}`);
  await fixtureReady(page, ENCODED);
  await page.click('#menu-button');
  await sheetReady(page, 'sheet-menu', 'section menu open');
  check(await page.locator('#sheet-menu [data-section-nav="fixture"]').getAttribute('aria-current') === 'page', 'section is not current in the menu');
  await assertTrap(page, 'sheet-menu');
  await page.click('#sheet-menu #logout');
  await waitLogin(page);
  await signIn(page, { remember: true });
  await until('re-login restores the encoded section hash', () => hashOf(page) === deep);
  await fixtureReady(page, ENCODED);

  // Another tab's sign-out reaches this section through the storage event.
  const other = await context.newPage();
  await other.goto(`${ORIGIN}/#/s/fixture/runs/42`);
  await fixtureReady(other, 'runs/42');
  await page.click('#menu-button');
  await page.click('#sheet-menu #logout');
  await waitLogin(page);
  await waitLogin(other);
  await signIn(other, { remember: true });
  await until('the other tab returns to its section', () => hashOf(other) === '#/s/fixture/runs/42');
  await fixtureReady(other, 'runs/42');

  // A revoked bearer turns the next section request into the app's 401 handling.
  await revokeLive(other);
  await other.click('#fixture-refresh');
  await waitLogin(other);
  await signIn(other);
  await until('401 return restores the section', () => hashOf(other) === '#/s/fixture/runs/42');
  await fixtureReady(other, 'runs/42');
  await other.close();

  await signIn(page);
  await page.goto(`${ORIGIN}/#/s/nope`);
  await until('an unregistered section opens Agents', async () => hashOf(page).startsWith('#/g/') && await exists(page, 'li.agent-card'));
  for (const [hash, id, what] of [['#/s/fixture-broken', 'fixture-broken', 'module load failure'], ['#/s/fixture/throw', 'fixture', 'mount failure']]) {
    const logged = await sectionFailureLogged(guard, id, what);
    await page.goto(`${ORIGIN}/${hash}`);
    await textUntil(page, '#section-error', 'could not be shown.', `${what} is contained`);
    await logged();
    if (what === 'mount failure') {
      check(guard.seen.some((text) => text.includes('fixture mount failure')), `the console lacks the mount failure's cause: ${JSON.stringify(guard.seen)}`);
    }
    check(!await exists(page, '#fixture-heading'), `${what} left module content`);
    await page.click('#section-error-agents');
    await until(`${what}: Back to Agents`, async () => hashOf(page).startsWith('#/g/') && await exists(page, 'li.agent-card'));
    await focusedOn(page, 'main', `${what}: Back to Agents focuses the list`);
  }
  await page.goto(`${ORIGIN}/#/s/fixture`);
  await fixtureReady(page, '');
  const updateLogged = await sectionFailureLogged(guard, 'fixture', 'update failure');
  await page.click('#fixture-throw');
  await textUntil(page, '#section-error', 'Fixture could not be shown.', 'an update failure is contained');
  await updateLogged();
  check(guard.seen.some((text) => text.includes('fixture update failure')), `the console lacks the update failure's cause: ${JSON.stringify(guard.seen)}`);
  await noHorizontalOverflow(page, 'section error');
  await touchTargets(page, 'section error');
}

// What the listener answers while a section's plugin reloads or after it crashes: the page still
// lists the section, its files are gone and its requests get 503. The integration tests check
// those answers with a real crash; here they are intercepted.
async function sectionsPluginDown(open) {
  const { page, guard } = await open({ viewport: { width: 390, height: 844 } });
  const link = '#/s/fixture/runs/42';
  const module = '/static/plugins/fixture/main.js';
  await openApp(page, link, { remember: true });
  await fixtureReady(page, 'runs/42');

  guard.expect(SECTION_FAILURE);
  guard.expect(/plugins\/fixture\//);
  guard.withheld.add(module);
  const gone = (u) => u.origin === ORIGIN && u.pathname === module;
  const refused = (u) => u.origin === ORIGIN && u.pathname.startsWith('/api/plugins/fixture/');
  await page.route(gone, (route) => route.fulfill({ status: 404, contentType: 'text/plain', body: 'not found' }));
  await page.route(refused, (route) => route.fulfill({
    status: 503, headers: { 'retry-after': '5' }, contentType: 'application/json',
    body: JSON.stringify({ error: { code: 'unavailable', message: 'web plugin unavailable' } }),
  }));
  await page.click('#fixture-refresh');
  await textUntil(page, '#fixture-status', 'Status failed: 503', 'the open section reports the outage');
  const explained = async (what) => {
    await textUntil(page, '#section-error', 'Fixture could not be shown. Its plugin may be reloading or stopped.', what);
    check(hashOf(page) === link, `${what}: the link became ${hashOf(page)}`);
  };
  await page.reload();
  await explained('a browser reload during the outage explains it');
  check(await page.title() === 'Fixture · yinz', `outage title ${await page.title()}`);
  await noHorizontalOverflow(page, 'section outage');
  await touchTargets(page, 'section outage');
  await page.click('#menu-button');
  await sheetReady(page, 'sheet-menu', 'menu during the outage');
  check(JSON.stringify(await navLabels(page, '#sheet-menu')) === JSON.stringify(SECTION_LABELS), 'the menu dropped the unavailable section');
  await page.click('#sheet-menu [data-section-home]');
  await until('Agents during the outage', async () => hashOf(page).startsWith('#/g/') && await exists(page, 'li.agent-card'));
  await page.goBack();
  await explained('Back returns to the unavailable section');

  await page.unroute(gone);
  await page.unroute(refused);
  await page.click('#section-error-reload');
  await fixtureReady(page, 'runs/42');
  check(hashOf(page) === link, `the recovered link became ${hashOf(page)}`);
}

async function sectionsSplit(open) {
  const { page } = await open({ viewport: { width: 900, height: 800 } });
  await openList(page);
  await page.click('#menu-button');
  await sheetReady(page, 'sheet-menu', 'split menu open');
  await page.click('#sheet-menu [data-section-nav="fixture"]');
  await fixtureReady(page, '');
  await focusedOn(page, 'section-main', 'split menu entry focuses the section');
  check(await exists(page, '#section-header') && !await exists(page, '#workbench-bar'), 'split section chrome');
  await noHorizontalOverflow(page, 'split section');
  await page.click('#fixture-timeline');
  await until('split list and Timeline', async () => await exists(page, '.split-view .list-page') && await exists(page, '#timeline .event'));
  check(await page.locator('#detail-back').getAttribute('aria-label') === 'Back to Fixture', 'split Timeline lacks Back to the section');
  await until('split Timeline focuses its pane', () => activeIs(page, '.detail-page'));
  await page.click('#detail-back');
  await fixtureReady(page, '');
  await page.click('#fixture-timeline');
  await until('split Timeline again', () => exists(page, '#detail-back'));
  await page.click(`${cardSelector('live:dev:8')} a.agent-open-area`);
  await until('another card opens without Back', async () =>
    decodeURIComponent(hashOf(page)).includes('live:dev:8') && !await exists(page, '#detail-back'));
}

// A section keeps its scroll offset across a Timeline or Agents visit, like the
// Agents list. The fixture's 'long' rows render only after its status reply, so
// the restore has to follow the module's content.
async function sectionScrollTop(page) {
  return page.evaluate(() => (document.querySelector('.section-workbench > .section-main') ?? document.scrollingElement).scrollTop);
}

async function scrollSectionTo(page, top) {
  await page.evaluate((y) => (document.querySelector('.section-workbench > .section-main') ?? document.scrollingElement)
    .scrollTo({ top: y, behavior: 'instant' }), top);
  const reached = await sectionScrollTop(page);
  check(Math.abs(reached - top) < 2, `the long section did not scroll (${reached})`);
}

async function longSectionReady(page) {
  await fixtureReady(page, 'long');
  await until('long section rows', async () => await page.locator('#fixture-rows li').count() === 80);
}

async function sectionScrollRestored(page, top, what) {
  await longSectionReady(page);
  await until(what, async () => Math.abs(await sectionScrollTop(page) - top) < 2);
}

// Element.click() leaves the offset alone; Playwright's click would scroll the button into view.
const clickInPlace = (page, id) => page.evaluate((i) => document.getElementById(i).click(), id);

async function sectionsScrollReturn(open, viewport) {
  const { page } = await open({ viewport });
  await openList(page);
  await page.evaluate(() => { location.hash = '#/s/fixture/long'; });
  await longSectionReady(page);
  // A late font subset would shift the rows after the scroll (see groupHistoryScroll).
  await waitForAppFont(page);
  await waitForAppFont(page, 'U+100-10FFFF');
  const top = 900;
  await scrollSectionTo(page, top);

  await clickInPlace(page, 'fixture-timeline');
  await until('Timeline from the long section', async () => hashOf(page) === detailHash() && await exists(page, '#timeline .event'));
  await page.click('#detail-back');
  await sectionScrollRestored(page, top, 'Back to the section restores its offset');

  await clickInPlace(page, 'fixture-timeline');
  await until('Timeline again', () => exists(page, '#timeline .event'));
  await page.goBack();
  await sectionScrollRestored(page, top, 'browser Back restores the section offset');

  await clickInPlace(page, 'fixture-agents');
  await until('openAgents from the long section', () => exists(page, 'li.agent-card'));
  await page.goBack();
  await sectionScrollRestored(page, top, 'Back from Agents restores the section offset');

  // A subpath entry keeps its own offset too.
  await clickInPlace(page, 'fixture-runs');
  await fixtureReady(page, 'runs/42');
  await page.goBack();
  await sectionScrollRestored(page, top, 'Back from a subpath restores the section offset');
}

async function trailingControlsVisible(page, where, ids) {
  const bad = await page.evaluate((ids) => ids.filter((id) => {
    const node = document.getElementById(id);
    if (!node) return true;
    const r = node.getBoundingClientRect();
    return r.width < 1 || r.left < 0 || r.right > innerWidth;
  }), ids);
  check(!bad.length, `${where}: commands outside the viewport: ${bad.join(', ')}`);
}

async function sectionsDesktop(open) {
  const { page, guard } = await open({ viewport: { width: 1280, height: 800 } });
  guard.expect(SECTION_FAILURE);
  await openList(page);
  check(JSON.stringify(await navLabels(page, '#workbench-bar')) === JSON.stringify(SECTION_LABELS), 'bar does not list Agents then sections');
  check(await page.locator('#workbench-bar [data-section-home]').getAttribute('aria-current') === 'page', 'Agents is not current in the bar');
  await page.click('#workbench-bar [data-section-nav="fixture"]');
  await fixtureReady(page, '');
  await focusedOn(page, 'section-main', 'bar entry focuses the section');
  check(await page.locator('#workbench-bar [data-section-nav="fixture"]').getAttribute('aria-current') === 'page', 'Fixture is not current');
  for (const absent of ['#menu-button', '#list-refresh', '#start-agent', '#switch-group', '#workbench-connection', '#section-header']) {
    check(!await exists(page, absent), `section mode rendered ${absent}`);
  }
  await noHorizontalOverflow(page, 'desktop section');

  const brokenLogged = await sectionFailureLogged(guard, 'fixture-broken', 'broken section');
  await page.click('#workbench-bar [data-section-nav="fixture-broken"]');
  await textUntil(page, '#section-error', 'Broken fixture could not be shown.', 'broken section through the bar');
  await brokenLogged();
  await focusedOn(page, 'section-main', 'switching sections focuses the section');
  await page.click('#workbench-bar [data-section-nav="fixture"]');
  await fixtureReady(page, '');
  await focusedOn(page, 'section-main', 'switching back focuses the section');

  await page.click('#workbench-siri');
  await page.locator('#workbench-siri-panel').waitFor();
  await page.keyboard.press('Escape');
  await until('Siri closes and returns focus', async () => !await exists(page, '#workbench-siri-panel') && await activeId(page) === 'workbench-siri');
  await page.click('#logout-all');
  await page.locator('.workbench-confirm').getByRole('button', { name: 'Cancel' }).click();
  await focusedOn(page, 'logout-all', 'cancelled Revoke all restores focus');

  // Crossing the desktop boundary from bar or header controls keeps focus in the section.
  const mountsBefore = await textOf(page, '#fixture-mounts');
  await page.focus('#workbench-siri');
  await page.setViewportSize({ width: 1000, height: 800 });
  await page.locator('#section-header').waitFor();
  await focusedOn(page, 'section-main', 'narrowing from the bar keeps focus');
  await page.focus('#section-back');
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.locator('#workbench-bar').waitFor();
  await focusedOn(page, 'section-main', 'widening from the header keeps focus');
  check(await textOf(page, '#fixture-mounts') === mountsBefore, 'a tier change remounted the module');

  await page.click('#fixture-timeline');
  await until('desktop Timeline', async () => await exists(page, '#timeline .event') && await exists(page, '#workbench-bar') && await exists(page, '.list-page'));
  check(await page.locator('#detail-back').getAttribute('aria-label') === 'Back to Fixture', 'desktop Timeline lacks Back to the section');
  await page.click('#detail-back');
  await fixtureReady(page, '');
  await page.click('#fixture-timeline');
  await until('desktop Timeline again', () => exists(page, '#detail-back'));
  await page.goBack();
  await fixtureReady(page, '');
  await focusedOn(page, 'section-main', 'browser Back from the Timeline focuses the section');
  await page.click('#workbench-bar [data-section-home]');
  await until('Agents through the bar', () => exists(page, 'li.agent-card'));
  await focusedOn(page, 'main', 'the Agents nav button focuses the list');

  // The narrowest desktop bar holds every allowed section without hiding commands.
  await page.setViewportSize({ width: 1100, height: 720 });
  await noHorizontalOverflow(page, '1100px Agents bar with eight sections');
  await trailingControlsVisible(page, '1100px Agents bar', ['list-refresh', 'start-agent', 'workbench-push', 'workbench-siri', 'logout', 'logout-all']);
  await page.goBack();
  await fixtureReady(page, '');
  await noHorizontalOverflow(page, '1100px section bar with eight sections');
  await trailingControlsVisible(page, '1100px section bar', ['workbench-push', 'workbench-siri', 'logout', 'logout-all']);
  await page.click('#workbench-bar [data-section-nav="filler-8"]');
  await until('the last section through the scrolled strip', async () => hashOf(page) === '#/s/filler-8' && await exists(page, '#fixture-heading'));
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goBack();
  await fixtureReady(page, '');

  // Sign-out progress appears inline in the bar only, then re-login restores the section.
  let release;
  const held = new Promise((resolve) => { release = resolve; });
  await page.route('**/api/logout', async (route) => {
    const response = await route.fetch();
    await held;
    await route.fulfill({ response });
  });
  await page.click('#logout');
  await page.locator('#workbench-logout-progress').waitFor();
  check(await page.locator('#logout-progress').evaluate((node) => getComputedStyle(node).clipPath) !== 'none', 'desktop sign-out also showed the progress toast');
  release();
  await waitLogin(page);
  await signIn(page);
  await until('re-login restores the section', () => hashOf(page) === '#/s/fixture');
  await fixtureReady(page, '');
}

async function defaultNoSections(open) {
  const { page } = await open({ viewport: { width: 390, height: 844 } });
  await openList(page);
  await page.click('#menu-button');
  await sheetReady(page, 'sheet-menu', 'menu open');
  check(!await exists(page, '.section-nav, [data-section-nav], [data-section-home]'), 'default menu shows section navigation');
  await page.keyboard.press('Escape');
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.locator('#workbench-bar').waitFor();
  check(!await exists(page, '.section-nav, [data-section-nav], [data-section-home]'), 'default bar shows section navigation');
  await page.goto(`${ORIGIN}/#/s/fixture`);
  await until('a section link opens Agents', async () => hashOf(page).startsWith('#/g/') && await exists(page, 'li.agent-card'));
  check(!await exists(page, '#section-main'), 'default app rendered a section page');
}

async function desktopBarBeforeData(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  fx.rows = [];
  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  await page.goto(`${ORIGIN}/#/`, { waitUntil: 'commit' });
  await signIn(page);
  await until('first /api/agents held', () => fx.held.length === 1);
  await page.locator('#workbench-bar').waitFor();
  await textUntil(page, '#workbench-connection', 'Connecting', 'connection status before data');
  check(await exists(page, '#list-refresh') && await exists(page, '#start-agent'), 'agents controls missing before data');
  check(!await page.locator('#start-agent').isDisabled(), 'Start agent disabled before data');
  const route = fx.held.shift();
  await route.fulfill({ status: 200, headers: { 'content-type': 'application/json', 'cache-control': 'no-store' }, body: JSON.stringify(agents(fx)) });
  await until('first response delivered', async () => !((await textOf(page, '#workbench-connection')) || '').includes('Connecting'));
  check(await exists(page, '#list-refresh') && await exists(page, '#start-agent') && await exists(page, '#workbench-connection'), 'agents controls missing after data');
  await page.click('#start-agent');
  const sheet = page.locator('#task-start');
  await sheet.getByLabel('Provider').selectOption('codex');
  await sheet.getByLabel('Project').selectOption('Review');
  await sheet.getByLabel('Worktree').selectOption('/review');
  await sheet.getByRole('button', { name: 'Start agent', exact: true }).click();
  await textUntil(page, '.banner', 'Waiting for codex', 'launch in progress');
  check(!await exists(page, '#task-start'), 'the Start task stayed open after its launch');
  check(await exists(page, '#start-agent') && await page.locator('#start-agent').isDisabled(), 'Start agent was removed during a launch');
  check(await exists(page, '#workbench-connection') && await exists(page, '#list-refresh'), 'agents controls missing during a launch');
}

async function menuSheetAcrossGroupsAndTiers(open) {
  const { page } = await open({ viewport: { width: 390, height: 844 } });
  await openApp(page, groupRoute('browser-check', 0));
  await until('agent cards', () => exists(page, 'li.agent-card'));
  for (const sheet of ['sheet-menu', 'sheet-logout-all']) {
    await switchGroup(page, 'browser-check', 0);
    await page.click('#menu-button');
    if (sheet === 'sheet-logout-all') await page.click('#sheet-menu #logout-all');
    await sheetReady(page, sheet, `${sheet} open`);
    await page.evaluate((hash) => { location.hash = hash; }, groupRoute('peer', 0));
    await until('group changed under the sheet', async () => hashOf(page) === groupRoute('peer', 0) && await exists(page, cardSelector('live:peer:9')));
    check(await exists(page, `#${sheet}`), `${sheet} closed on a group change`);
    check(await focusInside(page, sheet), `${sheet} lost focus on a group change`);
    check(await activeId(page) !== 'main', 'the list took focus from an open sheet');
    await page.keyboard.press('Escape');
    await until(`${sheet} closes`, async () => !await exists(page, `#${sheet}`));
  }
  await page.click('#menu-button');
  await sheetReady(page, 'sheet-menu', 'menu open before widening');
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.locator('#workbench-bar').waitFor();
  await until('desktop closes the menu', async () => !await exists(page, '#sheet-menu'));
  await page.setViewportSize({ width: 390, height: 844 });
  await page.locator('#list-header').waitFor();
  check(!await exists(page, '#sheet-menu'), 'narrowing reopened the menu');
}

// ---------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------
// Desktop Tab Groups panel, All | Waiting filter and compact cards (>= 1100px)

const panelLinkFor = (page, hash) => page.locator(`#tab-groups-panel a[href="${hash}"]`);
const isFocused = (locator) => locator.evaluate((el) => el === document.activeElement);
const shownCards = (page) => page.locator('.list-main .agent-card').evaluateAll((cards) => cards.map((card) => card.dataset.agentId));

async function panelLayout(page) {
  return page.evaluate(() => {
    const pane = document.querySelector('.split-view > .list-page');
    const panel = document.getElementById('tab-groups-panel');
    const body = panel.querySelector('.group-panel-body');
    const title = pane.querySelector(':scope > .list-main > .agent-section > .section-title')?.getBoundingClientRect();
    const box = panel.getBoundingClientRect();
    const paneTop = pane.getBoundingClientRect().top + pane.clientTop;
    return {
      paneTop, paneBottom: paneTop + pane.clientHeight, paneHeight: pane.clientHeight, scrollTop: pane.scrollTop,
      panelTop: box.top, panelBottom: box.bottom, panelHeight: box.height,
      pinned: panel.classList.contains('group-panel-pinned'), position: getComputedStyle(panel).position,
      bodyScrolls: body.scrollHeight > body.clientHeight + 1, bodyTop: body.scrollTop,
      titleTop: title?.top, titleBottom: title?.bottom, titleHeight: title?.height,
    };
  });
}

// The sticky group heading sits directly below the pinned panel, or at the pane top when unpinned.
async function headingFollowsPanel(page, pinned, what) {
  const pane = page.locator('.split-view > .list-page');
  await pane.evaluate((el) => { el.scrollTop = Math.min(300, el.scrollHeight - el.clientHeight); });
  let last;
  try {
    await until(what, async () => {
      last = await panelLayout(page);
      return last.scrollTop > 0 && last.pinned === pinned && last.position === (pinned ? 'sticky' : 'static') &&
        (pinned ? Math.abs(last.panelTop - last.paneTop) <= 1 && Math.abs(last.titleTop - last.panelBottom) <= 1
          : last.panelBottom <= last.paneTop + 1 && Math.abs(last.titleTop - last.paneTop) <= 1);
    });
  } catch (e) {
    throw new Error(`${e.message}: ${JSON.stringify(last)}`);
  }
  return last;
}

async function tabGroupsPanelLabels(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const release = { id: 0, name: 'Release' };
  const first = row(fx, AGENT_ID, 'waiting', { tab_group: release });
  const busy = row(fx, 'live:dev:8', 'busy', { tab_group: release });
  const twin = row(fx, 'live:dev:9', 'waiting', { tab_group: { id: 1, name: 'Release' } });
  const peerGroup = { session: 'peer', current_session: false, tab_group: { id: 3, name: 'Reviews' } };
  // A waiting row without live controls still counts towards its group's badge.
  const unopenable = row(fx, 'live:peer:1', 'waiting', { ...peerGroup, ref: null, run: null });
  const peer = row(fx, 'live:peer:2', 'busy', { ...peerGroup, detail_id: peerSelector('a') });
  const spaced = row(fx, 'live:build team:7', 'idle', { session: 'build team', current_session: false });
  const doubled = row(fx, 'live:build  team:7', 'waiting', { session: 'build  team', current_session: false });
  const ungrouped = row(fx, 'live:dev:10', 'idle', { tab_group: null });
  const ownerless = row(fx, 'live:unknown:12', 'idle', { session: undefined, tab_group: release });
  fx.rows = [first, busy, twin, unopenable, peer, spaced, doubled, ungrouped, ownerless];
  await openList(page);
  const home = groupRoute('browser-check', 0);
  await expectSelection(page, first, 'term');
  const entries = await page.locator('#tab-groups-panel .group-link').evaluateAll((links) => links.map((link) => [
    link.hash, link.getAttribute('aria-current'), link.querySelector('.section-name').textContent,
    link.querySelector('.section-count').textContent, link.querySelector('.group-waiting > [aria-hidden="true"]')?.textContent ?? null,
    link.querySelector('.group-waiting > .visually-hidden')?.textContent ?? null, link.querySelector('.section-session').textContent,
  ]));
  const expected = [
    [home, 'page', 'Release', ' · 2 agents', '! 1', ', 1 waiting', 'Session browser-check · Group 0'],
    [groupRoute('browser-check', 1), null, 'Release', ' · 1 agent', '! 1', ', 1 waiting', 'Session browser-check · Group 1'],
    [groupRoute('peer', 3), null, 'Reviews', ' · 2 agents', '! 1', ', 1 waiting', 'Session peer'],
    [groupRoute('build team', 0), null, 'Default', ' · 1 agent', null, null, '2 of 2 · Session build team'],
    [groupRoute('build  team', 0), null, 'Default', ' · 1 agent', '! 1', ', 1 waiting', '1 of 2 · Session build  team'],
    [groupRoute('browser-check', null), null, 'Tab group unavailable', ' · 1 agent', null, null, 'Session browser-check'],
    [groupRoute(null, null), null, 'Tab group unavailable', ' · 1 agent', null, null, 'Owning session unknown'],
  ];
  check(JSON.stringify(entries) === JSON.stringify(expected), `panel group labels differ: ${JSON.stringify(entries)}`);
  const names = await page.locator('#tab-groups-panel .group-link').evaluateAll((links) => links.map((link) => link.textContent));
  console.log(`Tab Groups panel link text: ${JSON.stringify(names)}`);
  check(await page.getByRole('link', { name: /^Reviews · 2 agents ?, 1 waiting ?Session peer$/ }).count() === 1,
    'the waiting count is missing from the group link name');
  const badge = await page.locator('#tab-groups-panel .group-waiting').first().evaluate((el) => {
    const style = getComputedStyle(el);
    return { colour: style.color, border: style.borderTopColor, background: style.backgroundColor };
  });
  check(badge.colour === 'rgb(251, 191, 36)' && badge.border === badge.colour && badge.background === 'rgb(48, 38, 23)',
    `waiting badge is not amber: ${JSON.stringify(badge)}`);
  // One labelled landmark: the panel's list is not a second navigation region.
  check(await page.getByRole('navigation', { name: 'Tab Groups', exact: true }).count() === 1 &&
    await page.locator('.list-page').getByRole('navigation').count() === 1, 'the panel must be exactly one navigation landmark');
  check(await page.locator('#list-next-waiting').getAttribute('aria-label') === '4 need you. Next waiting agent' &&
    (await page.title()).startsWith('(4) '), 'global attention changed');
  await noHorizontalOverflow(page, 'Tab Groups panel at 1280px');
  await noClippedControls(page, 'Tab Groups panel at 1280px');

  const length = await page.evaluate(() => history.length);
  const peerLink = panelLinkFor(page, groupRoute('peer', 3));
  await peerLink.click();
  await expectSelection(page, peer, 'timeline');
  check(hashOf(page) === groupRoute('peer', 3) && await page.evaluate(() => history.length) === length + 1,
    'one click did not push the group URL');
  check(await peerLink.getAttribute('aria-current') === 'page' && await isFocused(peerLink) &&
    await panelLinkFor(page, home).getAttribute('aria-current') === null, 'the selected panel link lost focus or aria-current');
  check(await page.getByRole('dialog').count() === 0 && !await exists(page, '#sheet-groups'), 'panel navigation opened a dialog');
  check(JSON.stringify(await shownCards(page)) === JSON.stringify([unopenable.id, peer.id]) &&
    !await exists(page, `${cardSelector(unopenable.id)} a`), 'the peer group cards are wrong');
  await textUntil(page, '#agent-group-title', 'Reviews', 'the peer group heading');
  await page.goBack();
  await expectSelection(page, first, 'term');
  check(hashOf(page) === home && await panelLinkFor(page, home).getAttribute('aria-current') === 'page', 'Back did not restore the group');
}

async function tabGroupsPanelCap(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const home = { id: 0, name: 'Home' };
  const waiting = row(fx, AGENT_ID, 'waiting', { tab_group: home });
  const cards = Array.from({ length: 20 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle', { tab_group: home }));
  const others = Array.from({ length: 29 }, (_, i) =>
    row(fx, `live:dev:${60 + i}`, i % 3 ? 'idle' : 'waiting', { tab_group: { id: i + 1, name: `Group ${i + 1}` } }));
  // An idle preview, so Next starts at the group's own waiting agent.
  fx.rows = [cards[0], waiting, ...cards.slice(1), ...others];
  await openList(page);
  check(await page.locator('#tab-groups-panel .group-link').count() === 30, 'the panel did not list every group');
  const g = await panelLayout(page);
  check(g.panelHeight <= g.paneHeight * 0.35 + 1, `panel exceeds its cap: ${JSON.stringify(g)}`);
  check(g.bodyScrolls && g.pinned && g.position === 'sticky', `long group list did not scroll inside a pinned panel: ${JSON.stringify(g)}`);
  check(g.paneHeight - g.panelHeight - g.titleHeight >= g.paneHeight / 2, `the pinned chrome squeezed the cards: ${JSON.stringify(g)}`);
  const body = page.locator('#tab-groups-panel .group-panel-body');
  await body.evaluate((el) => { el.scrollTop = el.scrollHeight; });
  const scrolled = await panelLayout(page);
  check(scrolled.bodyTop > 0 && scrolled.scrollTop === 0, 'the group list did not scroll inside its own scrollport');
  await headingFollowsPanel(page, true, 'the panel and group heading stay pinned while the cards scroll');
  const pane = page.locator('.split-view > .list-page');
  await pane.evaluate((el) => { el.scrollTop = el.scrollHeight; });
  await page.focus('#list-next-waiting');
  await page.keyboard.press('Enter');
  const card = page.locator(`${cardSelector(waiting.id)} .agent-open-area`);
  await until('Next reveals the waiting card below the pinned chrome', () => focusedListCardVisible(card, true));
  check(await card.evaluate((el) => el.getBoundingClientRect().top >=
    document.getElementById('tab-groups-panel').getBoundingClientRect().bottom - 1), 'Next revealed the card under the panel');
}

async function tabGroupsPanelShortViewport(open) {
  const { page, fx } = await open({ viewport: { width: 1100, height: 360 } });
  // A short session keeps the 26px heading to two lines, so a 1280x800 pane can pin the panel.
  fx.session = 'ops';
  const ops = { session: 'ops', tab_group: { id: 0, name: 'Ops' } };
  const waiting = Array.from({ length: 10 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'waiting', ops));
  const idle = Array.from({ length: 4 }, (_, i) => row(fx, `live:dev:${40 + i}`, 'idle', ops));
  const others = Array.from({ length: 7 }, (_, i) => row(fx, `live:dev:${60 + i}`, 'idle', { session: 'ops', tab_group: { id: i + 1, name: `G${i + 1}` } }));
  fx.rows = [...idle, ...waiting, ...others];
  await openList(page);
  check(await page.locator('#tab-groups-panel .group-link').count() === 8, 'the panel did not list every group');
  // The minimum font applies at layout, so measure the rendered seven-character label.
  const waitingWidth = await page.locator('#list-filter-waiting').evaluate((el) => el.getBoundingClientRect().width);
  check(waitingWidth >= 90, `Firefox did not apply the enlarged minimum font (Waiting: ${waitingWidth}px)`);
  await page.click('#list-filter-waiting');
  await until('the Waiting filter shows only waiting cards', async () =>
    JSON.stringify(await shownCards(page)) === JSON.stringify(waiting.map((r) => r.id)));
  const g = await panelLayout(page);
  check(!g.pinned && g.position === 'static', `the panel pinned in a short pane: ${JSON.stringify(g)}`);
  await headingFollowsPanel(page, false, 'the unpinned panel scrolls away and the heading sticks at the pane top');
  const pane = page.locator('.split-view > .list-page');
  await pane.evaluate((el) => { el.scrollTop = el.scrollHeight; });
  await page.focus('#list-next-waiting');
  await page.keyboard.press('Enter');
  const card = page.locator(`${cardSelector(waiting[0].id)} .agent-open-area`);
  await until('Next reveals the waiting card below the heading in a short pane', () => card.evaluate((el) => {
    const rect = el.getBoundingClientRect();
    const pane = el.closest('.list-page');
    const paneTop = pane.getBoundingClientRect().top + pane.clientTop;
    const heading = el.closest('.agent-section').querySelector(':scope > .section-title').getBoundingClientRect();
    return el === document.activeElement && rect.top >= heading.bottom - 1 && rect.top < paneTop + pane.clientHeight &&
      el.contains(document.elementFromPoint((rect.left + rect.right) / 2, rect.top + 3));
  }));
  await page.setViewportSize({ width: 1280, height: 800 });
  await headingFollowsPanel(page, true, 'a taller pane re-pins the panel with the heading below it');
  await page.setViewportSize({ width: 1100, height: 360 });
  await headingFollowsPanel(page, false, 'a short pane unpins the panel again with the heading at the pane top');
}

async function tabGroupsPanelFilter(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const home = { id: 0, name: 'Home' };
  const busy = row(fx, 'live:dev:8', 'busy', { tab_group: home });
  const first = row(fx, AGENT_ID, 'waiting', { tab_group: home });
  const idleRow = row(fx, 'live:dev:9', 'idle', { tab_group: home });
  const second = row(fx, 'live:dev:10', 'waiting', { tab_group: home });
  const elsewhere = row(fx, 'live:dev:11', 'waiting', { tab_group: { id: 1, name: 'Elsewhere' } });
  const quiet = row(fx, 'live:dev:12', 'idle', { tab_group: { id: 2, name: 'Quiet' } });
  fx.rows = [busy, first, idleRow, second, elsewhere, quiet];
  await openList(page);
  await expectSelection(page, busy, 'timeline');
  const pressed = async () => [await page.getAttribute('#list-filter-all', 'aria-pressed'), await page.getAttribute('#list-filter-waiting', 'aria-pressed')].join();
  check(await pressed() === 'true,false' && await page.getByRole('group', { name: 'Show agents', exact: true }).count() === 1,
    'the filter must start on All');
  check(await page.getByRole('region', { name: 'Home · 4 agents Session browser-check', exact: true }).count() === 1,
    'the filter buttons changed the group region name');
  const title = await page.title();
  const nextName = await page.locator('#list-next-waiting').getAttribute('aria-label');
  const detailTitle = await textOf(page, '#detail-header .header-title');
  check(title.startsWith('(3) ') && nextName === '3 need you. Next waiting agent', 'unexpected global attention');

  await page.click('#list-filter-waiting');
  await until('Waiting shows only waiting cards', async () => JSON.stringify(await shownCards(page)) === JSON.stringify([first.id, second.id]));
  check(await pressed() === 'false,true', 'Waiting is not pressed');
  check(await page.title() === title && await page.locator('#list-next-waiting').getAttribute('aria-label') === nextName,
    'the filter changed global attention');
  // The preview stays on the hidden busy agent, and no card claims it.
  check(await textOf(page, '#detail-header .header-title') === detailTitle && await page.locator(selectedCard).count() === 0 &&
    hashOf(page) === groupRoute('browser-check', 0), 'the filter changed the preview or the route');

  const next = page.locator('#list-next-waiting');
  for (const target of [first, second, elsewhere, first]) {
    await next.focus();
    await page.keyboard.press('Enter');
    await until(`Next reveals ${target.id} under the filter`, () => focusedListCardVisible(page.locator(`${cardSelector(target.id)} .agent-open-area`)));
    check(await pressed() === 'false,true', 'Next or a group switch reset the filter');
  }
  const extra = row(fx, 'live:dev:13', 'idle', { tab_group: home });
  fx.rows = [busy, first, idleRow, second, extra, elsewhere, quiet];
  await refreshFixture(page, fx, '/api/agents');
  check(JSON.stringify(await shownCards(page)) === JSON.stringify([first.id, second.id]) && await pressed() === 'false,true',
    'a poll reset the filter');

  await switchGroup(page, 'browser-check', 2);
  await textUntil(page, '#list-filter-empty', 'No waiting agents in this group.', 'the filtered empty state');
  check(await pressed() === 'false,true' && !await exists(page, '#list-empty') && !(await shownCards(page)).length,
    'the filtered empty state lost the toggle or showed the list empty state');
  check(await page.title() === title, 'switching groups under the filter changed the title');

  await switchGroup(page, 'browser-check', 0);
  const focusCard = page.locator(`${cardSelector(first.id)} .agent-open-area`);
  await focusCard.focus();
  fx.rows = [busy, row(fx, AGENT_ID, 'busy', { tab_group: home }), idleRow, second, extra, elsewhere, quiet];
  await until('a focused card that stops waiting leaves and focus falls back to the list', async () =>
    !await exists(page, cardSelector(first.id)) && await activeId(page) === 'main');
  await page.click('#list-filter-all');
  await until('All restores every card', async () => (await shownCards(page)).length === 5);
  await expectSelection(page, busy, 'timeline');
  check(await textOf(page, '#detail-header .header-title') === detailTitle, 'All changed the preview');
}

async function tabGroupsPanelPollFocus(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const home = { id: 0, name: 'Home' };
  const agent = row(fx, AGENT_ID, 'waiting', { tab_group: home });
  const neighbor = row(fx, 'live:dev:8', 'idle', { tab_group: home });
  const second = row(fx, 'live:dev:9', 'idle', { tab_group: { id: 1, name: 'Second' } });
  const third = row(fx, 'live:dev:10', 'idle', { tab_group: { id: 2, name: 'Third' } });
  fx.rows = [agent, neighbor, second, third];
  await openList(page);
  const links = page.locator('#tab-groups-panel .group-link');
  const thirdLink = panelLinkFor(page, groupRoute('browser-check', 2));
  check(await links.last().getAttribute('href') === groupRoute('browser-check', 2), 'the third group must start last');
  await thirdLink.focus();
  fx.rows = [third, agent, neighbor, second];
  await until('a poll moves the focused group link first', async () =>
    await links.first().getAttribute('href') === groupRoute('browser-check', 2));
  check(await isFocused(thirdLink), 'the poll dropped focus from the reordered panel link');
  check(hashOf(page) === groupRoute('browser-check', 0), 'the reorder changed the group');
  fx.rows = [agent, neighbor, second];
  await until('a poll removes the focused group', async () => await links.count() === 2);
  await until('focus falls back to the current panel link', () => isFocused(panelLinkFor(page, groupRoute('browser-check', 0))));

  let order = [agent, neighbor, second];
  for (const control of ['.agent-open-area', '.agent-open', '.quick-key[data-key="1"]']) {
    const target = page.locator(`${cardSelector(agent.id)} ${control}`);
    await target.focus();
    const handle = await target.elementHandle();
    order = order[0] === agent ? [neighbor, agent, second] : [agent, neighbor, second];
    fx.rows = order;
    await until(`a poll reorders the cards around ${control}`, async () =>
      await page.locator('.list-main .agent-card').first().getAttribute('data-agent-id') === order[0].id);
    check(await handle.evaluate((el) => el === document.activeElement), `the poll dropped focus from ${control}`);
  }
}

async function tabGroupsPanelTierFocus(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const home = { id: 0, name: 'Home' };
  const waiting = row(fx, AGENT_ID, 'waiting', { tab_group: home });
  const filler = Array.from({ length: 24 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'idle', { tab_group: home }));
  const second = row(fx, 'live:dev:9', 'idle', { tab_group: { id: 1, name: 'Second' } });
  const third = row(fx, 'live:dev:10', 'idle', { tab_group: { id: 2, name: 'Third' } });
  fx.rows = [...filler.slice(0, 6), waiting, ...filler.slice(6), second, third];
  await openList(page);
  const group = groupRoute('browser-check', 0);
  const resize = async (width) => {
    await page.setViewportSize({ width, height: 800 });
    await page.locator(width >= 1100 ? '#workbench-bar' : '.split-view #list-header').waitFor();
  };
  // (i) A panel link leaves with the panel.
  await panelLinkFor(page, groupRoute('browser-check', 1)).focus();
  await resize(1099);
  await until('a removed panel link hands focus to the list', async () => await activeId(page) === 'main');
  check(hashOf(page) === group, 'leaving desktop changed the group');
  // (ii) So does a filter button, and the filter returns with desktop.
  await resize(1280);
  await page.click('#list-filter-waiting');
  await until('Waiting shows the waiting card', async () => JSON.stringify(await shownCards(page)) === JSON.stringify([waiting.id]));
  await page.focus('#list-filter-waiting');
  await resize(1099);
  await until('a removed filter button hands focus to the list', async () => await activeId(page) === 'main');
  check((await shownCards(page)).length === 25 && !await exists(page, '#list-filter'), 'split applied the desktop filter');
  await resize(1280);
  await until('Waiting persists across the round trip', async () =>
    await page.getAttribute('#list-filter-waiting', 'aria-pressed') === 'true' && (await shownCards(page)).length === 1);
  await page.click('#list-filter-all');
  await until('All restores every card', async () => (await shownCards(page)).length === 25);
  // (iii) The split Switch group command hands focus to the current panel link.
  await resize(1099);
  await page.focus('#switch-group');
  await resize(1100);
  await until('Switch group hands focus to the current panel link', () => isFocused(panelLinkFor(page, group)));
  // (iv) A focused card hidden beneath the pinned panel is not revealed by a tier change.
  await resize(1280);
  const card = page.locator(`${cardSelector(waiting.id)} .agent-open-area`);
  await card.focus();
  const pane = page.locator('.split-view > .list-page');
  await until('the panel is pinned', async () => (await panelLayout(page)).pinned);
  await pane.evaluate((el, id) => {
    const target = document.querySelector(`.agent-card[data-agent-id="${id}"]`).getBoundingClientRect();
    el.scrollTop += target.top - document.getElementById('tab-groups-panel').getBoundingClientRect().top - 4;
  }, waiting.id);
  await nextFrame(page);
  check(await card.evaluate((el) => {
    const rect = el.getBoundingClientRect();
    const panel = document.getElementById('tab-groups-panel').getBoundingClientRect();
    return el === document.activeElement && rect.top >= panel.top && rect.bottom <= panel.bottom;
  }), 'the focused card is not beneath the pinned panel');
  const top = await pane.evaluate((el) => el.scrollTop);
  await resize(1099);
  await until('resize keeps the offset of a card hidden beneath the panel', () => pane.evaluate((el, top) =>
    Math.abs(el.scrollTop - top) <= 1, top));
  check(await isFocused(card) && hashOf(page) === group, 'resize moved card focus or changed the group');
}

async function tabGroupsPanelCompactCards(open, coarse) {
  for (const scheme of ['light', 'dark']) {
    const { page, fx } = await open({ viewport: { width: 1024, height: 844 }, colorScheme: scheme, hasTouch: coarse });
    const longReply = FILLER.repeat(6).slice(0, 512);
    fx.rows = [
      row(fx, AGENT_ID, 'waiting', { title: 'Review the change', last_reply: { text: 'Ready for your review.', truncated: false } }),
      row(fx, 'live:dev:8', 'busy', { title: 'Refactor parser', last_reply: { text: longReply, truncated: false } }),
      row(fx, 'live:peer:9', 'idle', { title: 'Peer agent', wrapper: true, focused: true, current_session: false,
        session: 'peer', host: 'box', badges: [{ text: '<custom context>', tone: 'info' }], last_reply: { text: 'Upstream preview', truncated: true } }),
    ];
    await openList(page);
    const where = `compact desktop cards ${coarse ? 'coarse' : 'fine'} ${scheme}`;
    const measure = () => page.evaluate((sel) => {
      const card = document.querySelector(sel);
      const title = card.querySelector('.agent-title');
      const reply = card.querySelector('.agent-reply');
      const ts = getComputedStyle(title), rs = getComputedStyle(reply), cs = getComputedStyle(card);
      const luminance = (colour) => {
        const rgb = colour.match(/[\d.]+/g).slice(0, 3).map((v) => Number(v) / 255).map((v) => v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
        return rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722;
      };
      const contrast = (a, b) => (Math.max(luminance(a), luminance(b)) + 0.05) / (Math.min(luminance(a), luminance(b)) + 0.05);
      const current = document.querySelector('.agent-card:has(.agent-open-area[aria-current="page"])');
      return {
        height: card.getBoundingClientRect().height, padding: parseFloat(getComputedStyle(card.querySelector('.card-main')).paddingTop),
        replyHeight: reply.getBoundingClientRect().height, lineHeight: parseFloat(rs.lineHeight),
        titleSize: parseFloat(ts.fontSize), replySize: parseFloat(rs.fontSize),
        titleContrast: contrast(ts.color, cs.backgroundColor), replyContrast: contrast(rs.color, cs.backgroundColor),
        text: reply.textContent, clamp: rs.webkitLineClamp, border: cs.borderLeftWidth,
        needs: getComputedStyle(document.querySelector('.card-needs-person')).borderLeftColor, busy: cs.borderLeftColor,
        outline: current && getComputedStyle(current).outlineStyle !== 'none' && parseFloat(getComputedStyle(current).outlineWidth) >= 2,
        media: { dark: matchMedia('(prefers-color-scheme: dark)').matches, coarse: matchMedia('(pointer: coarse)').matches, fine: matchMedia('(pointer: fine)').matches },
      };
    }, cardSelector('live:dev:8'));
    await page.emulateMedia({ colorScheme: scheme });
    const split = await measure();
    await page.setViewportSize({ width: 1280, height: 844 });
    await page.locator('#workbench-bar').waitFor();
    await page.emulateMedia({ colorScheme: scheme });
    const desk = await measure();
    check(desk.media.dark === (scheme === 'dark') && desk.media.coarse === coarse && desk.media.fine === !coarse,
      `${where}: wrong colour scheme or pointer emulation: ${JSON.stringify(desk.media)}`);
    check(desk.height < split.height && desk.padding < split.padding, `${where}: cards are not denser than at 1024px: ${JSON.stringify({ split, desk })}`);
    check(desk.titleSize < 16 && desk.replySize < 14, `${where}: typography did not tighten: ${JSON.stringify(desk)}`);
    check(desk.titleContrast >= 4.5 && desk.replyContrast >= 4.5, `${where}: low text contrast: ${JSON.stringify(desk)}`);
    check(desk.clamp === '3' && desk.replyHeight <= desk.lineHeight * 3 + 1, `${where}: reply exceeds three lines: ${JSON.stringify(desk)}`);
    check(desk.text === `${longReply.slice(0, 160)}…`, `${where}: long preview lost its cap or ellipsis`);
    check(desk.border === '5px' && desk.needs !== desk.busy, `${where}: status bars changed: ${JSON.stringify(desk)}`);
    check(desk.outline, `${where}: the previewed card lost its outline`);
    check(JSON.stringify(await page.locator('.list-main .state-text:visible').allTextContents()) === JSON.stringify(['Needs you', 'Working']),
      `${where}: card state badges missing or reordered`);
    await noHorizontalOverflow(page, where);
    await noClippedControls(page, where);
    if (coarse) {
      await touchTargets(page, where, '.list-main');
    } else {
      const keys = await page.locator('.list-main .quick-key').evaluateAll((buttons) => buttons.map((button) => {
        const rect = button.getBoundingClientRect();
        return { height: rect.height, hit: document.elementFromPoint((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2) === button };
      }));
      check(keys.length > 0 && keys.every((key) => key.height >= 28 && key.height <= 36 && key.hit),
        `${where}: fine-pointer quick keys are not compact and hit-testable: ${JSON.stringify(keys)}`);
    }
    console.log(`${where}: card ${split.height}px at 1024 -> ${desk.height}px at 1280; title/reply ${desk.titleSize}/${desk.replySize}px; contrast ${desk.titleContrast.toFixed(2)}/${desk.replyContrast.toFixed(2)}`);
    await switchGroup(page, 'peer', 0);
    check((await textOf(page, '.custom-row .badges')).includes('<custom context>') &&
      await page.locator('.custom-row .badges .badge').count() === 1, `${where}: the custom badge did not render as text`);
    check(await textOf(page, `${cardSelector('live:peer:9')} .agent-reply`) === 'Upstream preview…', `${where}: upstream truncation cue missing`);
  }
}

async function tabGroupsPanelAbsent(open) {
  for (const width of [390, 1024]) {
    const { page, fx } = await open({ viewport: { width, height: 844 } });
    const waiting = row(fx, AGENT_ID, 'waiting');
    const idle = row(fx, 'live:dev:8', 'idle');
    const other = row(fx, 'live:dev:9', 'waiting', { tab_group: { id: 1, name: 'Second' } });
    fx.rows = [waiting, idle, other];
    await openList(page);
    check(!await exists(page, '#tab-groups-panel') && !await exists(page, '#list-filter') &&
      !await exists(page, '.section-title-bar') && !await exists(page, '#workbench-bar'), `the desktop panel or filter rendered at ${width}px`);
    check(await page.locator('#agent-group-title').evaluate((el) => el.matches('h2.section-title')) &&
      (await shownCards(page)).length === 2, `the group heading or cards changed at ${width}px`);
    await page.click('#switch-group');
    await sheetReady(page, 'sheet-groups', `the picker opens at ${width}px`);
    check(await page.locator('#sheet-groups').getByRole('navigation', { name: 'Tab groups', exact: true }).count() === 1 &&
      await page.locator('#sheet-groups .group-waiting').count() === 2, `the picker lacks its waiting badges at ${width}px`);
    await page.locator(`#sheet-groups a[href="${groupRoute('browser-check', 1)}"]`).click();
    await until(`the picker selects the group at ${width}px`, async () =>
      hashOf(page) === groupRoute('browser-check', 1) && !await exists(page, '#sheet-groups') && await activeId(page) === 'main');
  }
}

// ---------------------------------------------------------------------------------------
// Detail action toolbar (720 px and wider)

const PENDING_LAUNCH = 'yinz.web.v1.pending-launch';
const TOOLBAR_IDS = ['toolbar-focus', 'toolbar-interrupt', 'toolbar-keys', 'toolbar-move', 'toolbar-dupe', 'toolbar-fork', 'toolbar-close'];
const savedPendingLaunch = (page) => page.evaluate((key) => sessionStorage.getItem(key), PENDING_LAUNCH);
const forgetPendingLaunch = (page) => page.evaluate((key) => sessionStorage.removeItem(key), PENDING_LAUNCH);
const toolbarHasFocus = (page) => page.evaluate(() => !!document.querySelector('.action-toolbar')?.contains(document.activeElement));

/** The header's rows stay inside its box, and nothing below starts above it. */
async function headerClear(page, where) {
  const bad = await page.evaluate(() => {
    const header = document.getElementById('detail-header').getBoundingClientRect();
    const out = [];
    for (const sel of ['.action-bar', '#detail-header .segmented']) {
      const r = document.querySelector(sel)?.getBoundingClientRect();
      if (r && (r.top < header.top - 0.5 || r.bottom > header.bottom + 0.5)) {
        out.push(`${sel} ${Math.round(r.top)}..${Math.round(r.bottom)} outside the header ${Math.round(header.top)}..${Math.round(header.bottom)}`);
      }
    }
    for (const sel of ['.banners', '#panel-term', '#panel-timeline']) {
      const node = document.querySelector(sel);
      const r = node?.checkVisibility() ? node.getBoundingClientRect() : null;
      if (r && r.top < header.bottom - 0.5) out.push(`${sel} starts at ${Math.round(r.top)}, above the header bottom ${Math.round(header.bottom)}`);
    }
    return out;
  });
  check(!bad.length, `${where}: header overlap: ${bad.join(', ')}`);
}

async function toolbarRows(page) {
  return page.evaluate(() => new Set([...document.querySelectorAll('.action-toolbar button')]
    .map((el) => Math.round(el.getBoundingClientRect().top))).size);
}

async function composerReachable(page, where) {
  const input = page.locator('#composer-input');
  await input.scrollIntoViewIfNeeded();
  check(await input.evaluate((el) => {
    const r = el.getBoundingClientRect();
    return r.height > 0 && r.top >= 0 && r.bottom <= innerHeight + 1;
  }), `${where}: the composer cannot be scrolled into view`);
}

async function toolbarFit(page, where, min = 44) {
  await noHorizontalOverflow(page, where);
  await noClippedControls(page, where);
  await touchTargets(page, where, '.action-bar', min);
  await headerClear(page, where);
}

async function openToolbarDetail(open, viewport = { width: 1024, height: 720 }) {
  const opened = await open({ viewport });
  await openDetail(opened.page);
  await opened.page.locator('.action-toolbar').waitFor();
  return opened;
}

async function actionToolbarVisibility(open) {
  const { page, fx } = await openToolbarDetail(open);
  const toolbar = page.getByRole('toolbar', { name: 'Agent actions' });
  const ids = await toolbar.locator('button').evaluateAll((nodes) => nodes.map((node) => node.id));
  check(JSON.stringify(ids) === JSON.stringify(TOOLBAR_IDS), `local toolbar controls: ${ids.join(', ')}`);
  const labels = await toolbar.locator('button').allTextContents();
  check(JSON.stringify(labels.map((text) => text.trim())) === JSON.stringify(['Focus', 'Interrupt', 'Send keys', 'Move', 'Dupe', 'Fork ▾', 'Close']),
    `local toolbar labels: ${labels.join(', ')}`);
  check(!(await exists(page, '#overflow-button')), 'the wide detail kept More actions');
  check(await page.locator('#toolbar-close').evaluate((el) => el.classList.contains('button-danger')), 'Close is not a danger button');
  check(await page.evaluate(() => {
    const bar = document.querySelector('.action-bar');
    return bar.previousElementSibling.classList.contains('detail-summary') && bar.nextElementSibling.matches('.segmented[role="tablist"]');
  }), 'the toolbar is not directly below the title row');
  check(!(await exists(page, '.action-note')), 'a local agent showed the peer note');

  fx.live = { selectable: false };
  await fixturePoll(page, fx);
  await until('unselectable Focus is aria-disabled', async () => await page.getAttribute('#toolbar-focus', 'aria-disabled') === 'true');
  check(await page.locator('#toolbar-focus').evaluate((el) => !el.disabled && el.tabIndex === 0), 'unselectable Focus left the tab order');
  // Playwright treats aria-disabled as disabled; force a real click on the guarded control.
  await page.click('#toolbar-focus', { force: true });
  await idle(page);
  check(fx.count('/api/agent/focus') === 0, 'unselectable Focus sent a request');
  fx.live = {};

  fx.gone = true;
  await fixturePoll(page, fx);
  await textUntil(page, '#banner-agent-gone', 'gone', 'gone agent banner');
  check(!(await exists(page, '.action-toolbar, #overflow-button')), 'a gone agent kept live actions');
  fx.gone = false;
  await page.evaluate((hash) => { location.hash = hash; }, detailHash('run-6') + '&bind=0');
  await textUntil(page, '#banner-stored', 'stored', 'stored run');
  check(!(await exists(page, '.action-toolbar, #overflow-button')), 'a stored run showed live actions');

  const scoped = await openScopedPeer(open, { viewport: { width: 1024, height: 720 } });
  await scoped.page.locator('.action-toolbar').waitFor();
  const peerIds = await scoped.page.locator('.action-toolbar button').evaluateAll((nodes) => nodes.map((node) => node.id));
  check(JSON.stringify(peerIds) === JSON.stringify(TOOLBAR_IDS.slice(0, 3)), `peer toolbar controls: ${peerIds.join(', ')}`);
  check((await scoped.page.locator('#toolbar-focus').textContent()).trim() === `Focus → ${scoped.peer.session}`, 'peer Focus does not name its session');
  await textUntil(scoped.page, '.action-note', `Move, Dupe, Fork and Close belong to session ${scoped.peer.session}.`, 'peer management note');
  check(await scoped.page.locator('.action-note').evaluate((el) => !el.closest('[role="toolbar"]') && el.tabIndex < 0), 'peer note is inside the toolbar or focusable');
  await detailContrast(scoped.page, 'peer toolbar');
}

/**
 * At 720px and wider a timeline reader opens the inspector's Reader tab with
 * focus on the tab: no sheet and no backdrop.
 */
async function inspectorReaderReady(page, text, what) {
  await until(what, () => page.evaluate((text) => {
    const panel = document.getElementById('inspector-panel-reader');
    return !!panel && panel.textContent.includes(text) && document.activeElement?.id === 'inspector-tab-reader'
      && !document.querySelector('.sheet-layer, #sheet-reader');
  }, text));
}

/** At 720px and wider, Send keys opens the inspector's Keys tab with focus, never a sheet. */
async function keysTabReady(page, what) {
  await until(what, () => page.evaluate(() => {
    const panel = document.getElementById('inspector-panel-keys');
    return !!panel && panel.querySelectorAll('.key-grid .quick-key').length === 19
      && document.activeElement?.id === 'inspector-tab-keys' && !document.querySelector('.sheet-layer, #sheet-keys');
  }));
}

async function actionToolbarBoundary(open) {
  const { page, fx } = await open({ viewport: { width: 719, height: 720 } });
  await openDetail(page);
  check(await exists(page, '#overflow-button') && !(await exists(page, '.action-bar, [id^="toolbar-"]')), '719px lost More actions or showed the toolbar');
  const phoneHeader = (await detailGeometry(page)).header;
  const resize = (width) => page.setViewportSize({ width, height: 720 });

  await page.click('#overflow-button');
  await sheetReady(page, 'sheet-overflow', 'More actions at 719px');
  await resize(720);
  await until('720px closes More actions and focuses the toolbar', async () =>
    !(await exists(page, '#sheet-overflow')) && await activeId(page) === 'toolbar-focus');
  check(!(await exists(page, '#overflow-button')), '720px kept More actions');
  check(!(await page.evaluate(() => document.body.classList.contains('scroll-locked'))), 'the closed sheet kept the scroll lock');

  await resize(719);
  await until('719px returns focus to More actions', async () => await activeId(page) === 'overflow-button');
  await page.click('#overflow-button');
  await page.click('#action-interrupt');
  await sheetReady(page, 'sheet-interrupt-confirm', 'Interrupt confirmation at 719px');
  await resize(720);
  await until('720px cancels the Interrupt confirmation and focuses the toolbar', async () =>
    !(await exists(page, '#sheet-interrupt-confirm')) && await activeId(page) === 'toolbar-focus');
  await idle(page);
  check(fx.count('/api/agent/keys') === 0, 'resizing confirmed the Interrupt');

  await page.click('#toolbar-interrupt');
  await until('armed Interrupt', async () => await activeId(page) === 'toolbar-interrupt-cancel');
  await resize(719);
  await until('narrowing drops the armed Interrupt and focuses More actions', async () =>
    !(await exists(page, '#toolbar-interrupt-confirm')) && await activeId(page) === 'overflow-button');
  await resize(720);
  await page.locator('#toolbar-interrupt').waitFor();
  check(!(await exists(page, '#toolbar-interrupt-confirm')), 'the toolbar reappeared armed');

  await page.click('#toolbar-fork');
  await page.locator('#toolbar-fork-strip [data-provider]').first().focus();
  await resize(719);
  await until('narrowing drops the Fork strip and focuses More actions', async () =>
    !(await exists(page, '#toolbar-fork-strip')) && await activeId(page) === 'overflow-button');
  await resize(720);
  await page.locator('#toolbar-fork').waitFor();
  check(!(await exists(page, '#toolbar-fork-strip')) && await page.getAttribute('#toolbar-fork', 'aria-expanded') === 'false',
    'the Fork strip reappeared');

  // Send keys opens the inspector's Keys tab. Narrowing hands an open Keys tab
  // and its unsent sequence to the phone sheet. Sheets that survive a tier
  // change return focus to the current equivalent of their opener.
  await page.click('#toolbar-keys');
  await keysTabReady(page, 'Send keys from the toolbar');
  await page.click('#inspector-panel-keys .quick-key[data-key="y"]');
  await textUntil(page, '#keys-sequence', 'y', 'a one-key sequence in the Keys tab');
  await resize(719);
  await page.locator('#overflow-button').waitFor();
  await sheetReady(page, 'sheet-keys', 'narrowing hands Keys to the phone sheet');
  check(await textOf(page, '#sheet-keys #keys-sequence') === 'y', 'the hand-off lost the unsent sequence');
  await page.keyboard.press('Escape');
  await until('closing Send keys after narrowing focuses More actions', async () =>
    !(await exists(page, '#sheet-keys')) && await activeId(page) === 'overflow-button');
  await page.click('#overflow-button');
  await page.click('#action-move');
  await sheetReady(page, 'sheet-move', 'Move from More actions');
  await resize(720);
  await page.locator('#toolbar-move').waitFor();
  check(await exists(page, '#sheet-move'), 'widening closed Move');
  await page.keyboard.press('Escape');
  await until('closing Move after widening focuses the toolbar', async () =>
    !(await exists(page, '#sheet-move')) && await activeId(page) === 'toolbar-focus');

  await resize(719);
  await page.locator('#overflow-button').waitFor();
  await nextFrame(page);
  const header = await page.evaluate(() => ({
    height: document.getElementById('detail-header').getBoundingClientRect().height,
    variable: getComputedStyle(document.getElementById('detail-header')).getPropertyValue('--action-bar-height'),
  }));
  check(Math.abs(header.height - phoneHeader) <= 1 && header.variable.trim() === '',
    `the toolbar height leaked into the phone header: ${JSON.stringify({ ...header, phoneHeader })}`);
  check(header.height <= 96, `phone header over budget after resizing: ${header.height}`);
}

async function actionToolbarInterrupt(open) {
  const { page, fx } = await openToolbarDetail(open, { width: 1100, height: 720 });
  const keys = () => fx.count('/api/agent/keys');
  const interrupt = page.locator('#toolbar-interrupt');
  const before = await interrupt.boundingBox();
  await interrupt.click();
  await until('Interrupt arms with focus on Cancel', async () =>
    await exists(page, '#toolbar-interrupt-confirm') && await activeId(page) === 'toolbar-interrupt-cancel');
  const cancel = await page.locator('#toolbar-interrupt-cancel').boundingBox();
  const send = await page.locator('#toolbar-interrupt-confirm').boundingBox();
  check(cancel.x <= before.x + 0.5 && cancel.x + cancel.width >= before.x + before.width - 0.5 && send.x >= before.x + before.width - 0.5,
    `armed controls do not keep Interrupt's box under Cancel: ${JSON.stringify({ before, cancel, send })}`);
  check(await page.locator('#toolbar-interrupt-confirm').evaluate((el) => el.classList.contains('button-danger')
    && el.getAttribute('aria-describedby') === 'toolbar-interrupt-prompt'), 'Send Esc is not a described danger button');
  for (const scheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme: scheme });
    await detailContrast(page, `armed Interrupt ${scheme}`);
  }
  await page.emulateMedia({ colorScheme: 'light' });
  await idle(page);
  check(keys() === 0, 'arming sent a key');
  await page.click('#toolbar-interrupt-cancel');
  await until('Cancel disarms and refocuses Interrupt', async () =>
    !(await exists(page, '#toolbar-interrupt-confirm')) && await activeId(page) === 'toolbar-interrupt');

  // Escape stays inside the toolbar: an open command-bar popover is not dismissed.
  await page.click('#workbench-connection');
  await page.locator('#workbench-metadata').waitFor();
  await page.focus('#toolbar-interrupt');
  await page.keyboard.press('Enter');
  await until('keyboard arm', async () => await activeId(page) === 'toolbar-interrupt-cancel');
  await page.keyboard.press('Escape');
  await until('Escape disarms and refocuses Interrupt', async () =>
    !(await exists(page, '#toolbar-interrupt-confirm')) && await activeId(page) === 'toolbar-interrupt');
  check(await exists(page, '#workbench-metadata'), 'toolbar Escape also dismissed the command-bar popover');
  await page.keyboard.press('Escape');
  await until('the next Escape reaches the popover', async () => !(await exists(page, '#workbench-metadata')));
  await idle(page);
  check(keys() === 0, 'Cancel or Escape sent a key');

  // Leaving the toolbar cancels an armed Interrupt without taking focus back,
  // so a later click where Send keys was is never a stale confirmation.
  for (const leave of ['pointer', 'keyboard', 'tab']) {
    await page.click('#toolbar-interrupt');
    await until(`arm before leaving by ${leave}`, async () => await activeId(page) === 'toolbar-interrupt-cancel');
    if (leave === 'pointer') await page.click('#composer-input');
    else if (leave === 'keyboard') await page.keyboard.press('Tab');
    else await page.click('#tab-term');
    await until(`leaving by ${leave} disarms`, async () => !(await exists(page, '#toolbar-interrupt-confirm, #toolbar-interrupt-cancel')));
    await nextFrame(page);
    check(!(await toolbarHasFocus(page)), `leaving by ${leave} pulled focus back into the toolbar`);
    check(await page.getAttribute('#toolbar-interrupt', 'tabindex') === '0', `leaving by ${leave} lost Interrupt's tab stop `);
  }
  await page.click('#tab-timeline');
  await page.click('#toolbar-keys');
  await keysTabReady(page, 'Send keys after leaving an armed Interrupt');
  await setInspector(page, false);
  await idle(page);
  check(keys() === 0, 'leaving an armed Interrupt or clicking Send keys sent Esc');

  await page.click('#toolbar-interrupt');
  await page.click('#toolbar-interrupt-confirm');
  await until('one Esc', () => keys() === 1);
  check(JSON.stringify(fx.bodies('/api/agent/keys')[0]) === JSON.stringify({ agent: REF7, keys: ['esc'] }), 'Interrupt body changed');
  await textUntil(page, '#toast', 'Interrupt:', 'Interrupt result toast');
  check(!(await exists(page, '#toolbar-interrupt-confirm')) && await activeId(page) === 'toolbar-interrupt', 'confirming left the toolbar armed');

  await page.click('#toolbar-interrupt');
  await page.dblclick('#toolbar-interrupt-confirm');
  await until('double-clicked Send Esc sends once', () => keys() === 2);
  await idle(page);
  await nextFrame(page);
  check(keys() === 2 && !(await exists(page, '#sheet-keys')), 'a double-click on Send Esc sent twice or activated another control');

  for (const edge of [false, true]) {
    const box = await interrupt.boundingBox();
    await interrupt.dblclick({ position: { x: edge ? box.width - 3 : box.width / 2, y: box.height / 2 } });
    await idle(page);
    await fixturePoll(page, fx);
    check(keys() === 2, `a double-click on Interrupt (${edge ? 'right edge' : 'centre'}) sent Esc`);
    check(await toolbarHasFocus(page), 'a double-click on Interrupt moved focus out of the toolbar');
    if (await exists(page, '#toolbar-interrupt-cancel')) await page.click('#toolbar-interrupt-cancel');
  }

  fx.fail.set('/api/agent/keys', { mode: 'reply', times: 1, status: 409,
    body: { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } } });
  const reads = fx.count('/api/history');
  await page.click('#toolbar-interrupt');
  await page.click('#toolbar-interrupt-confirm');
  await textUntil(page, '#toast', 'Esc was not sent.', 'changed target message');
  await until('the changed target is read again', () => fx.count('/api/history') > reads);
  check(keys() === 3, 'the fenced Interrupt was retried');

  await page.click('#toolbar-interrupt');
  await page.locator('#toolbar-interrupt-confirm').waitFor();
  fx.retarget = true;
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await textUntil(page, '#timeline', 'Retargeted run message 3', 'identity change');
  await until('an identity change disarms and keeps focus in the toolbar', async () =>
    !(await exists(page, '#toolbar-interrupt-confirm')) && await activeId(page) === 'toolbar-focus');
  check(keys() === 3 && !(await exists(page, '#sheet-interrupt-confirm')), 'the identity change sent Esc or used the modal');
}

async function actionToolbarFocus(open) {
  for (const peer of [false, true]) {
    const opened = peer ? await openScopedPeer(open, { viewport: { width: 1024, height: 720 } }) : await openToolbarDetail(open);
    const { page, fx } = opened;
    const focus = page.locator('#toolbar-focus');
    await focus.waitFor();
    check((await focus.textContent()).trim() === (peer ? `Focus → ${opened.peer.session}` : 'Focus'), 'Focus label');
    const attempt = async (status, body) => {
      fx.fail.set('/api/agent/focus', { mode: 'reply', times: 1, status, body });
      await focus.click();
    };
    await attempt(409, { error: { code: 'unavailable', message: 'No terminal attached' } });
    await textUntil(page, '#toast', 'No terminal attached', 'native Focus reason');
    await attempt(200, { ok: false });
    await textUntil(page, '#toast', 'cannot read', 'unconfirmed Focus response');
    await focus.click();
    await textUntil(page, '#toast', peer ? `Desktop switched to session ${opened.peer.session}.` : 'Focused on the desktop.', 'Focus success');

    await idle(page);
    const posts = fx.count('/api/agent/focus');
    await focus.focus();
    await holdResponse(page, '/api/agent/focus');
    await page.keyboard.press('Enter');
    await waitForHeldResponse(page);
    check(await focus.getAttribute('aria-disabled') === 'true' && await focus.getAttribute('aria-busy') === 'true'
      && await activeId(page) === 'toolbar-focus', 'pending Focus lost keyboard focus or stayed available');
    await page.keyboard.press('Enter');
    await focus.click({ force: true });
    await nextFrame(page);
    check(fx.count('/api/agent/focus') === posts + 1 && await fetchCount(page, '/api/agent/focus') === posts + 1,
      'a pending Focus sent a second request');
    await releaseResponse(page);
    await until('Focus is available again', async () => await focus.getAttribute('aria-disabled') === null);

    if (!peer) fx.gone = true;
    await attempt(409, { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } });
    await textUntil(page, '#toast', 'The agent changed or disappeared.', 'changed agent message');
    await until('the changed agent loses the toolbar', async () => !(await exists(page, '.action-toolbar')));
  }
}

async function actionToolbarLaunch(open) {
  const { page, fx } = await openToolbarDetail(open);
  const posts = () => fx.count('/api/agent/dupe') + fx.count('/api/agent/fork');
  await page.focus('#toolbar-dupe');
  await holdResponse(page, '/api/agent/dupe');
  await page.keyboard.press('Enter');
  await waitForHeldResponse(page);
  const [duped] = fx.bodies('/api/agent/dupe');
  const stored = JSON.parse(await savedPendingLaunch(page));
  check(stored.operation === 'dupe' && stored.body.submission_id === duped.submission_id
    && duped.submission_id.startsWith(fx.launchInstance + '.'), 'Dupe did not persist its submission ID before posting');
  check(await activeId(page) === 'toolbar-dupe' && await page.getAttribute('#toolbar-dupe', 'aria-busy') === 'true'
    && await page.getAttribute('#toolbar-dupe', 'aria-disabled') === 'true', 'pending Dupe lost focus or its busy state');
  await textUntil(page, '.action-bar [role="status"]', 'Starting a duplicate', 'inline Dupe progress');
  await page.keyboard.press('Enter');
  await page.click('#toolbar-dupe', { force: true });
  await nextFrame(page);
  check(posts() === 1 && !(await exists(page, '#sheet-start')), 'a pending Dupe posted again or opened a sheet');
  await releaseResponse(page);
  await textUntil(page, '.banners', 'Waiting for codex', 'Dupe launch wait');
  check(!(await exists(page, '#sheet-start, .action-bar [role="status"]')), 'Dupe opened the start sheet or kept its progress');

  // A saved launch, from any operation, is recovered before anything new is sent.
  for (const button of ['toolbar-dupe', 'toolbar-fork']) {
    await page.click('#' + button);
    await page.locator('#sheet-start').getByRole('button', { name: 'Check launch' }).waitFor();
    check(!(await exists(page, '#toolbar-fork-strip')), 'a saved launch opened the Fork strip');
    await page.keyboard.press('Escape');
    await until('recovery closes back to the toolbar', async () => !(await exists(page, '#sheet-start')) && await activeId(page) === button);
    check(posts() === 1, 'a saved launch allowed a new submission');
  }
  await page.locator('.banners').getByRole('button', { name: 'Dismiss' }).click();
  await forgetPendingLaunch(page);

  await holdResponse(page, '/api/agent/launch-choices');
  await page.click('#toolbar-fork');
  // The loading status renders on click, before the reply arrives; wait for the
  // reply itself to reach the hold before releasing it.
  await waitForHeldResponse(page);
  await textUntil(page, '#toolbar-fork-strip [role="status"]', 'Loading providers', 'held provider choices');
  check(await page.getAttribute('#toolbar-fork', 'aria-expanded') === 'true'
    && await page.getAttribute('#toolbar-fork', 'aria-controls') === 'toolbar-fork-strip', 'Fork does not expose its strip');
  await releaseResponse(page);
  const chips = page.locator('#toolbar-fork-strip [data-provider]');
  await chips.first().waitFor();
  const providers = await chips.evaluateAll((nodes) => nodes.map((node) => node.dataset.provider));
  check(JSON.stringify(providers) === JSON.stringify(['muse', 'cursor']), `Fork chips: ${providers.join(', ')}`);
  await page.click('#toolbar-fork-cancel');
  await until('Cancel closes the strip', async () => !(await exists(page, '#toolbar-fork-strip')) && await activeId(page) === 'toolbar-fork');
  fx.fail.set('/api/agent/launch-choices', { mode: 'reply', times: 1, status: 503,
    body: { error: { code: 'unavailable', message: 'Choices unavailable' } } });
  await page.click('#toolbar-fork');
  await textUntil(page, '#toolbar-fork-strip [role="alert"]', 'Choices unavailable', 'provider choices error');
  await page.click('#toolbar-fork-retry');
  await chips.first().waitFor();
  await chips.first().focus();
  await page.keyboard.press('Escape');
  await until('Escape closes the strip', async () => !(await exists(page, '#toolbar-fork-strip')) && await activeId(page) === 'toolbar-fork');
  check(posts() === 1, 'browsing Fork choices launched an agent');

  await page.click('#toolbar-fork');
  await page.locator('#toolbar-fork-strip [data-provider="cursor"]').click();
  await textUntil(page, '.banners', 'Waiting for cursor', 'Fork launch wait');
  const [forked] = fx.bodies('/api/agent/fork');
  const forkStored = JSON.parse(await savedPendingLaunch(page));
  check(forked.kind === 'cursor' && JSON.stringify(forked.agent) === JSON.stringify(REF7)
    && forkStored.operation === 'fork' && forkStored.body.submission_id === forked.submission_id, 'Fork did not persist its submission');
  check(!(await exists(page, '#toolbar-fork-strip')) && await activeId(page) === 'toolbar-fork', 'Fork strip stayed open after launching');
  await page.locator('.banners').getByRole('button', { name: 'Dismiss' }).click();
  await forgetPendingLaunch(page);

  // A sent but unconfirmed launch names its action, keeps its saved submission
  // and offers Check launch. A later toolbar action clears the report.
  fx.fail.set('/api/agent/dupe', { mode: 'abort', times: 1 });
  await page.click('#toolbar-dupe');
  await textUntil(page, '.action-bar [role="alert"]', 'Dupe was not confirmed. Cannot reach yinz. The launch is saved',
    'unconfirmed Dupe');
  check(await savedPendingLaunch(page) !== null && await exists(page, '#toolbar-check-launch'),
    'an unconfirmed Dupe lost its saved launch or Check launch');
  await page.click('#toolbar-interrupt');
  await until('a later toolbar action clears the launch error', async () =>
    !(await exists(page, '.action-bar [role="alert"], #toolbar-check-launch')));
  await page.click('#toolbar-interrupt-cancel');
  await forgetPendingLaunch(page);

  fx.fail.set('/api/agent/fork', { mode: 'abort', times: 1 });
  await page.click('#toolbar-fork');
  await page.locator('#toolbar-fork-strip [data-provider="cursor"]').click();
  await textUntil(page, '.action-bar [role="alert"]', 'Fork was not confirmed.', 'unconfirmed Fork');
  await until('an unconfirmed Fork closes its strip', async () =>
    !(await exists(page, '#toolbar-fork-strip')) && await activeId(page) === 'toolbar-fork');
  await idle(page);
  const unconfirmed = posts();
  await page.click('#toolbar-check-launch');
  await page.locator('#sheet-start').getByRole('button', { name: 'Check launch' }).waitFor();
  check(posts() === unconfirmed && !(await exists(page, '.action-bar [role="alert"]')), 'Check launch posted or kept the error');
  await page.keyboard.press('Escape');
  await until('recovery closes back to the toolbar', async () => !(await exists(page, '#sheet-start')) && await toolbarHasFocus(page));
  await forgetPendingLaunch(page);

  await page.evaluate((key) => {
    window.__yinzOriginalSetItem = Storage.prototype.setItem;
    Storage.prototype.setItem = function (name, value) {
      if (name === key) throw new DOMException('Fixture quota exceeded', 'QuotaExceededError');
      return window.__yinzOriginalSetItem.call(this, name, value);
    };
  }, PENDING_LAUNCH);
  const before = posts();
  await page.click('#toolbar-dupe');
  await textUntil(page, '.action-bar [role="alert"]', 'Allow session storage', 'storage warning');
  await idle(page);
  check(posts() === before, 'a launch posted without a persisted submission');
  await page.evaluate(() => { Storage.prototype.setItem = window.__yinzOriginalSetItem; });

  // DetailView owns the submission: narrowing and same-identity retargets keep its reply.
  for (const change of ['narrow', 'retarget run', 'identity']) {
    const { page: p, fx: f } = await openToolbarDetail(open);
    await holdResponse(p, '/api/agent/dupe');
    await p.click('#toolbar-dupe');
    await waitForHeldResponse(p);
    if (change === 'narrow') {
      await p.setViewportSize({ width: 719, height: 720 });
      await p.locator('#overflow-button').waitFor();
    } else {
      f[change === 'identity' ? 'retarget' : 'retargetRun'] = true;
      await p.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
      await textUntil(p, '#timeline', 'Retargeted run message 3', `${change} while Dupe is pending`);
      if (change === 'retarget run') {
        await until('the remounted toolbar keeps the pending Dupe', async () => await p.getAttribute('#toolbar-dupe', 'aria-busy') === 'true');
      }
    }
    await releaseResponse(p);
    if (change === 'identity') {
      await nextFrame(p);
      check(!(await p.locator('.banners').textContent()).includes('Waiting for'), 'an identity change applied the earlier Dupe');
      await p.click('#toolbar-dupe');
      await p.locator('#sheet-start').getByRole('button', { name: 'Check launch' }).waitFor();
      check(f.count('/api/agent/dupe') === 1, 'recovery after an identity change posted again');
      continue;
    }
    await textUntil(p, '.banners', 'Waiting for codex', `Dupe wait after ${change}`);
    if (change === 'narrow') {
      const id = 'live:dev:9';
      f.rows = [row(f, AGENT_ID, 'idle'), row(f, id, 'idle', { pane_id: 'terminal_9', ref: { id, kind: 'codex', session_id: 'narrow-child' } })];
      await until('the narrowed wait verifies the child', () => decodeURIComponent(hashOf(p)).includes(id));
      check(await savedPendingLaunch(p) === null, 'the verified launch kept its receipt');
    }
  }
}

// The implicit preview's tab switch pushes an entry. The toolbar and a pending
// toolbar launch carry across it; a real history change still resets them.
async function actionToolbarImplicitTabs(open) {
  const viewport = { width: 1024, height: 720 };
  const { page } = await open({ viewport });
  await openList(page);
  await page.locator('.action-toolbar').waitFor();
  check(!hashOf(page).startsWith('#/a/'), `the preview is not implicit: ${hashOf(page)}`);
  await page.click('#toolbar-fork');
  await page.locator('#toolbar-fork-strip [data-provider]').first().waitFor();
  await page.click('#tab-timeline');
  await until('the implicit tab switch pushes the detail route', () => hashOf(page).startsWith('#/a/'));
  await nextFrame(page);
  check(await exists(page, '#toolbar-fork-strip') && await page.getAttribute('#toolbar-fork', 'aria-expanded') === 'true',
    'the implicit tab switch closed the Fork strip');
  await page.goBack();
  await until('history returns to the preview', () => !hashOf(page).startsWith('#/a/'));
  await page.locator('.action-toolbar').waitFor();
  await nextFrame(page);
  check(!(await exists(page, '#toolbar-fork-strip')), 'a history change kept the Fork strip');

  const { page: p, fx } = await open({ viewport });
  await openList(p);
  await p.locator('.action-toolbar').waitFor();
  await holdResponse(p, '/api/agent/dupe');
  await p.click('#toolbar-dupe');
  await waitForHeldResponse(p);
  await p.click('#tab-timeline');
  await until('the implicit tab switch with a pending Dupe', () => hashOf(p).startsWith('#/a/'));
  await nextFrame(p);
  check(await p.getAttribute('#toolbar-dupe', 'aria-busy') === 'true', 'the implicit tab switch dropped the pending Dupe');
  await textUntil(p, '.action-bar [role="status"]', 'Starting a duplicate', 'pending Dupe after the tab switch');
  await releaseResponse(p);
  await textUntil(p, '.banners', 'Waiting for codex', 'Dupe wait after the implicit tab switch');
  check(fx.count('/api/agent/dupe') === 1, 'the implicit tab switch posted the Dupe again');
}

async function actionToolbarFits(open, enlarged = false) {
  const { page, fx } = await openToolbarDetail(open);
  const sizes = enlarged ? [[1024, 720], [720, 480]] : [[1024, 720], [720, 720], [1100, 720], [1440, 780], [844, 390], [720, 480]];
  for (const [width, height] of sizes) {
    await page.setViewportSize({ width, height });
    await until('toolbar at the new size', () => exists(page, '.action-toolbar'));
    await nextFrame(page);
    const where = `${width}x${height}${enlarged ? ' enlarged text' : ''}`;
    // The desktop header is compact with a mouse.
    const min = width >= 1100 ? 32 : 44;
    await toolbarFit(page, where, min);
    const rows = await toolbarRows(page);
    if (!enlarged && width === 1024) check(rows === 1, `${where}: the idle toolbar has ${rows} rows, not one`);
    if (!enlarged && width === 720) check(rows === 2, `${where}: the idle toolbar has ${rows} rows, not two`);
    check((await detailGeometry(page)).timeline > 0, `${where}: the timeline has no height`);
    await composerReachable(page, where);

    await page.click('#toolbar-interrupt');
    await page.locator('#toolbar-interrupt-confirm').waitFor();
    await nextFrame(page);
    await toolbarFit(page, `${where} armed`, min);
    await page.click('#toolbar-interrupt-cancel');
    await page.click('#toolbar-fork');
    await page.locator('#toolbar-fork-strip [data-provider]').first().waitFor();
    await nextFrame(page);
    await toolbarFit(page, `${where} Fork strip`, min);
    await page.click('#toolbar-fork-cancel');
    fx.fail.set('/api/agent/launch-choices', { mode: 'reply', times: 1, status: 503,
      body: { error: { code: 'unavailable', message: 'Provider choices are unavailable while the server restarts.' } } });
    await page.click('#toolbar-fork');
    await page.locator('#toolbar-fork-retry').waitFor();
    await nextFrame(page);
    await toolbarFit(page, `${where} Fork error`, min);
    await page.click('#toolbar-fork-cancel');
  }
  if (!enlarged) {
    await page.setViewportSize({ width: 1024, height: 720 });
    for (const scheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme: scheme });
      await detailContrast(page, `toolbar ${scheme}`);
      await page.click('#toolbar-fork');
      await page.locator('#toolbar-fork-strip [data-provider]').first().waitFor();
      await detailContrast(page, `Fork strip ${scheme}`);
      await page.click('#toolbar-fork-cancel');
    }
    await page.emulateMedia({ colorScheme: 'light' });
  }

  // The Term tab keeps its regions below the header with banners and information.
  for (const [width, height] of enlarged ? [[720, 480]] : [[844, 390], [720, 480]]) {
    await page.setViewportSize({ width, height });
    await page.click('#tab-term');
    await terminalFits(page);
    const where = `Term ${width}x${height}${enlarged ? ' enlarged text' : ''}`;
    await page.click('#toolbar-dupe');
    await textUntil(page, '.banners', 'Waiting for codex', 'toolbar Dupe wait banner');
    await nextFrame(page);
    await toolbarFit(page, `${where} with a launch banner`);
    await composerReachable(page, `${where} with a launch banner`);
    await page.locator('.banners').getByRole('button', { name: 'Dismiss' }).click();
    await forgetPendingLaunch(page);
    fx.fail.set('/api/history', { mode: 'reply', times: 1000, status: 503, body: { error: { code: 'unavailable', message: 'Restarting' } } });
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await page.locator('#banner-offline').waitFor();
    await nextFrame(page);
    await toolbarFit(page, `${where} offline`);
    await composerReachable(page, `${where} offline`);
    fx.fail.delete('/api/history');
    await page.locator('#banner-offline').getByRole('button', { name: 'Retry' }).click();
    await page.locator('#banner-offline').waitFor({ state: 'detached' });
    // The inspector drawer overlays the detail without reflowing its header, and
    // closes before the toolbar takes a pointer (so there is no armed-with-drawer state).
    await setInspector(page, true);
    await toolbarFit(page, `${where} with the inspector drawer`);
    await setInspector(page, false);
    await page.click('#toolbar-interrupt');
    await page.locator('#toolbar-interrupt-confirm').waitFor();
    await nextFrame(page);
    await toolbarFit(page, `${where} after the drawer, armed`);
    await composerReachable(page, `${where} after the drawer`);
    await page.click('#toolbar-interrupt-cancel');
    await page.click('#tab-timeline');
  }
}

async function actionToolbarKeyboard(open) {
  const { page, fx } = await openToolbarDetail(open);
  fx.live = { selectable: false };
  await fixturePoll(page, fx);
  await until('Focus is aria-disabled', async () => await page.getAttribute('#toolbar-focus', 'aria-disabled') === 'true');
  await page.focus('#inspector-toggle');
  await page.keyboard.press('Tab');
  check(await activeId(page) === 'toolbar-focus', 'Tab did not enter the toolbar at an aria-disabled Focus');
  check(await page.locator('.action-toolbar [tabindex="0"]').count() === 1, 'the toolbar has more than one tab stop');
  for (const id of [...TOOLBAR_IDS.slice(1), TOOLBAR_IDS[0]]) {
    await page.keyboard.press('ArrowRight');
    check(await activeId(page) === id, `ArrowRight reached #${await activeId(page)}, not #${id}`);
  }
  await page.keyboard.press('ArrowLeft');
  check(await activeId(page) === 'toolbar-close', 'ArrowLeft did not wrap to Close');
  await page.keyboard.press('Home');
  check(await activeId(page) === 'toolbar-focus', 'Home did not reach Focus');
  await page.keyboard.press('End');
  check(await activeId(page) === 'toolbar-close', 'End did not reach Close');
  await page.keyboard.press('Tab');
  check(await activeId(page) === 'tab-timeline', `Tab left the toolbar for #${await activeId(page)}`);
  await page.keyboard.press('Shift+Tab');
  check(await activeId(page) === 'toolbar-close', 'Shift+Tab did not return to the last toolbar control');

  await page.keyboard.press('Home');
  fx.live = {};
  await fixturePoll(page, fx);
  await until('Focus is available', async () => await page.getAttribute('#toolbar-focus', 'aria-disabled') === null);
  fx.live = { selectable: false };
  await fixturePoll(page, fx);
  await until('Focus is unavailable again', async () => await page.getAttribute('#toolbar-focus', 'aria-disabled') === 'true');
  check(await activeId(page) === 'toolbar-focus', 'a poll that made Focus unavailable moved keyboard focus');
  await page.keyboard.press('Enter');
  await idle(page);
  check(fx.count('/api/agent/focus') === 0, 'an unavailable Focus sent a request');
  await page.keyboard.press('Tab');
  check(await activeId(page) === 'tab-timeline', 'Tab from an aria-disabled Focus did not leave the toolbar');
  await page.keyboard.press('Shift+Tab');
  check(await activeId(page) === 'toolbar-focus', 'Shift+Tab did not return to the aria-disabled Focus');
}

// ---------------------------------------------------------------------------------------
// Right Inspector (720px and wider)

/** The wide center: Timeline | Term only, with Timeline selected. */
async function wideTimeline(page, what) {
  await until(what, async () => await exists(page, '#tab-timeline[aria-selected="true"]')
    && !await exists(page, '#tab-details') && !await exists(page, '#detail-information-toggle'));
}

async function usageCard(page) {
  return page.evaluate(() => document.querySelector('#detail-inspector .inspector-usage .usage-full')?.innerText ?? null);
}

async function rightInspectorInfo(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await openList(page);
  await until('implicit Term preview', () => exists(page, '#tab-term[aria-selected="true"]'));
  check(!hashOf(page).startsWith('#/a/'), `the preview is not implicit: ${hashOf(page)}`);
  await expectInspector(page, true, 'an implicit preview opens the inspector at 1280px');
  check(!await exists(page, '#detail-information-toggle') && !await exists(page, '#tab-details'),
    'the wide detail kept the ⓘ disclosure or the Details tab');
  check(await page.locator('#detail-header [role="tablist"] [role="tab"]').evaluateAll((tabs) => tabs.map((t) => t.id).join()) === 'tab-timeline,tab-term,tab-split',
    'the center tablist is not Timeline | Term | Split');
  await until('preview usage card', async () => {
    const text = await usageCard(page);
    return text && ['Weekly', '9%', '5hr · 58%', '2d left'].every((part) => text.includes(part));
  });
  const order = await page.evaluate(() => [...document.querySelectorAll('#inspector-panel-info .inspector-card')].map((card) => card.className));
  check(order.length === 3 && order[0].includes('inspector-usage') && order[1].includes('inspector-agent') && order[2].includes('inspector-run'),
    `Info cards out of order: ${order.join(' | ')}`);
  await textUntil(page, '#detail-header-html .agent-header-task', 'Task', 'preview agent information');
  await textUntil(page, '#details', 'Run: run-7', 'preview run details');
  for (const id of ['details-previous', 'details-latest']) check(await page.locator(`#${id}`).isVisible(), `#${id} is not visible`);

  // An explicit route at 1440px: no click is needed, and Timeline stays selected.
  await page.setViewportSize({ width: 1440, height: 800 });
  await page.evaluate((hash) => { location.hash = hash; }, detailHash());
  await wideTimeline(page, 'explicit Timeline at 1440px');
  await expectInspector(page, true, 'the explicit route keeps the inspector open at 1440px');
  await textUntil(page, '#details', 'Run: run-7', 'explicit run details');
  check(await page.locator('#details-previous').isVisible(), 'lineage is not visible at 1440px');
  // A failed poll marks the quota stale; custom hook markup replaces the header.
  fx.fail.set('/api/usage', { mode: 'reply', times: 1, status: 503, body: { error: { message: 'Usage transport error' } } });
  await fixturePoll(page, fx, '/api/usage');
  await until('stale usage label', async () => (await usageCard(page))?.includes('Weekly · stale'));
  fx.header = 'custom';
  await fixturePoll(page, fx);
  await textUntil(page, '#detail-header-html', 'Custom hook output', 'custom agent-header markup');
  check(await page.locator('#detail-header-html h2').evaluate((h) => getComputedStyle(h).fontSize) === '18px', 'custom hook heading size');
  await page.locator('#custom-information').scrollIntoViewIfNeeded();
  check(await page.locator('#custom-information').isVisible(), 'custom hook control unreachable in the inspector');
  await noHorizontalOverflow(page, 'inspector with custom markup');
  await noClippedControls(page, 'inspector with custom markup');
  fx.header = 'short';
  // Without usage data the card explains the error.
  fx.fail.set('/api/usage', { mode: 'reply', times: 1, status: 503, body: { error: { message: 'Usage transport error' } } });
  await page.reload();
  await expectInspector(page, true, 'reloaded inspector');
  await until('usage error card', async () => (await usageCard(page))?.includes('Usage transport error'));
  // Stored runs have no usage poller and no usage card.
  await page.click('#details-previous');
  await textUntil(page, '#banner-stored', 'stored', 'stored run');
  await expectInspector(page, true, 'stored run inspector');
  await textUntil(page, '#details', 'Run: run-6', 'stored run details');
  check(!await exists(page, '#detail-inspector .inspector-usage') && !await exists(page, '#usage'), 'a stored run showed a usage card');
  await wideTimeline(page, 'stored Timeline');
  for (const scheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme: scheme });
    await detailContrast(page, `inspector ${scheme}`, '#detail-inspector');
  }
}

async function rightInspectorGeometry(open) {
  const { page, fx } = await open({ viewport: { width: 1100, height: 720 } });
  const agent = row(fx, AGENT_ID, 'busy');
  const peerGroup = { session: 'peer', current_session: false, tab_group: { id: 3, name: 'Reviews' } };
  fx.rows = [agent, row(fx, 'live:peer:1', 'idle', { ...peerGroup, ref: null, run: null })];
  await openDetail(page, detailHash());
  const geometry = () => page.evaluate(() => {
    const root = document.querySelector('.desktop-workbench');
    const box = (s) => document.querySelector(s)?.getBoundingClientRect();
    return { open: root.classList.contains('inspector-open'), tracks: getComputedStyle(root).gridTemplateColumns.split(' '),
      detail: box('.detail-page'), inspector: box('#detail-inspector'), width: innerWidth, scrollY };
  });
  const sizes = [[1100, false], [1279, false], [1280, true], [1440, true]];
  for (const [width, defaultOpen] of sizes) {
    await page.setViewportSize({ width, height: 720 });
    await expectInspector(page, defaultOpen, `${width}px default`);
    for (const opened of [defaultOpen, !defaultOpen]) {
      await setInspector(page, opened);
      const g = await geometry();
      if (opened) {
        check(g.open && g.tracks.length === 3 && parseFloat(g.tracks[2]) >= 280 && parseFloat(g.tracks[2]) <= 360
          && Math.abs(g.inspector.left - g.detail.right) <= 1 && Math.abs(g.inspector.right - g.width) <= 1,
        `${width}px open column geometry ${JSON.stringify(g)}`);
      } else check(!g.open && parseFloat(g.tracks[2]) === 0 && Math.abs(g.detail.right - g.width) <= 1, `${width}px closed column geometry ${JSON.stringify(g)}`);
      await noClippedControls(page, `${width}px inspector ${opened ? 'open' : 'closed'}`);
      await noHorizontalOverflow(page, `${width}px inspector ${opened ? 'open' : 'closed'}`);
    }
    await setInspector(page, defaultOpen);
  }
  // A user choice belongs to its band; any breakpoint crossing resets to the default.
  await setInspector(page, false);
  await page.setViewportSize({ width: 1279, height: 720 });
  await expectInspector(page, false, 'crossing 1280px shows the closed default');
  await page.setViewportSize({ width: 1440, height: 720 });
  await expectInspector(page, true, 'crossing back resets the earlier close to the open default');
  // Focus inside the column follows the band reset to the toggle.
  await page.focus('#details-previous');
  await page.setViewportSize({ width: 1279, height: 720 });
  await expectInspector(page, false, 'band reset with focus inside the column');
  await until('focus returns to the inspector toggle', async () => await activeId(page) === 'inspector-toggle');
  await page.setViewportSize({ width: 1024, height: 720 });
  await expectInspector(page, false, 'closed drawer at 1024px');
  await page.setViewportSize({ width: 1440, height: 400 });
  await expectInspector(page, true, 'short 1440px column');
  // The inspector scrolls on its own.
  fx.header = 'custom';
  await fixturePoll(page, fx);
  const scrolled = await page.evaluate(() => {
    const panel = document.getElementById('inspector-panel-info');
    const timeline = document.getElementById('timeline').scrollTop;
    panel.scrollTop = panel.scrollHeight;
    return { panel: panel.scrollTop, timeline: document.getElementById('timeline').scrollTop === timeline, page: scrollY };
  });
  check(scrolled.panel > 0 && scrolled.timeline && scrolled.page === 0, `inspector did not scroll independently ${JSON.stringify(scrolled)}`);
  fx.header = 'short';
  await page.setViewportSize({ width: 1440, height: 720 });
  // Reading position across collapse, expand, band reset and an append in the same task.
  await page.evaluate(() => { document.getElementById('timeline').scrollTop = 500; });
  await nextFrame(page);
  const anchor = await timelineAnchor(page);
  await setInspector(page, false);
  await sameAnchor(page, anchor, 'collapse');
  await setInspector(page, true);
  await sameAnchor(page, anchor, 'expand');
  await page.setViewportSize({ width: 1279, height: 720 });
  await expectInspector(page, false);
  await sameAnchor(page, anchor, 'band reset closed');
  await page.setViewportSize({ width: 1440, height: 720 });
  await expectInspector(page, true);
  await sameAnchor(page, anchor, 'band reset open');
  fx.latest += 1;
  await page.evaluate(() => { document.dispatchEvent(new Event('visibilitychange')); document.getElementById('inspector-toggle').click(); });
  await until('simultaneous appended event', () => exists(page, `#timeline [data-key="e${fx.latest}"]`));
  await expectInspector(page, false);
  await nextFrame(page);
  await sameAnchor(page, anchor, 'simultaneous append/collapse');
  await page.evaluate(() => { const el = document.getElementById('timeline'); el.scrollTop = el.scrollHeight; });
  await nextFrame(page);
  await setInspector(page, true);
  await until('pinned timeline stays at the bottom', async () => (await scrollState(page)).atBottom);
  await setInspector(page, false);
  await until('pinned timeline stays at the bottom after collapse', async () => (await scrollState(page)).atBottom);
  // xterm refits after every toggle and resize.
  await page.click('#tab-term');
  await terminalFits(page);
  for (const opened of [true, false]) {
    await setInspector(page, opened);
    await terminalFits(page);
  }
  for (const width of [1279, 1280, 1100]) {
    await page.setViewportSize({ width, height: 720 });
    await terminalFits(page);
  }
  await setInspector(page, true);
  await terminalFits(page);
  // No displayed detail: the third track stays closed even at 1280px.
  await page.setViewportSize({ width: 1280, height: 720 });
  await page.evaluate((hash) => { location.hash = hash; }, groupRoute('peer', 3));
  await until('empty peer group', async () => !await exists(page, '.detail-page') && await exists(page, '.agent-section'));
  const empty = await page.evaluate(() => {
    const root = document.querySelector('.desktop-workbench');
    return { open: root.classList.contains('inspector-open'), third: getComputedStyle(root).gridTemplateColumns.split(' ')[2] };
  });
  check(!empty.open && parseFloat(empty.third) === 0, `the empty group opened the inspector track ${JSON.stringify(empty)}`);
}

async function rightInspectorLineage(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 720 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  fx.originRun = 'run-5';
  const stored = (run) => detailHash(run) + '&bind=0';
  const lineage = () => page.evaluate(() => history.state?.yinzLineage ?? null);
  // From an explicit route.
  await openDetail(page, detailHash());
  await expectInspector(page, true);
  const length = await page.evaluate(() => history.length);
  await page.click('#details-previous');
  await until('Previous run pushes a stored Timeline', () => hashOf(page) === stored('run-6'));
  await textUntil(page, '#banner-stored', 'stored', 'stored banner');
  await wideTimeline(page, 'stored Timeline');
  check(JSON.stringify(await lineage()) === JSON.stringify({ id: AGENT_ID, run: 'run-7', archive: 'run-6' }), `previous lineage ${JSON.stringify(await lineage())}`);
  check(await page.evaluate(() => history.length) === length + 1, 'Previous run did not push one entry');
  await expectInspector(page, true, 'stored run keeps the inspector');
  await page.click('#details-origin');
  await until('Original run pushes a stored Timeline', () => hashOf(page) === stored('run-5'));
  check(JSON.stringify(await lineage()) === JSON.stringify({ id: AGENT_ID, run: 'run-7', archive: 'run-5' }), `origin lineage ${JSON.stringify(await lineage())}`);
  await page.goBack();
  await until('Back to the previous run', async () => hashOf(page) === stored('run-6') && await exists(page, '#banner-stored'));
  await page.goBack();
  await until('Back to the live run', async () => hashOf(page) === detailHash() && !await exists(page, '#banner-stored'));
  await page.goForward();
  await until('Forward to the previous run', async () => hashOf(page) === stored('run-6') && await exists(page, '#banner-stored'));
  await page.goBack();
  await until('Back again', () => hashOf(page) === detailHash());
  // Latest on an explicit route replaces the entry.
  await page.click('#tab-term');
  await until('explicit Term', () => hashOf(page) === detailHash('run-7', 'term'));
  const explicit = await page.evaluate(() => [history.length, history.state.yinzIndex]);
  await page.click('#details-latest');
  await until('Latest opens Timeline in place', () => hashOf(page) === detailHash());
  check(JSON.stringify(await page.evaluate(() => [history.length, history.state.yinzIndex])) === JSON.stringify(explicit),
    'Latest pushed on an explicit route');

  // From an implicit preview.
  const { page: p, fx: pfx } = await open({ viewport: { width: 1280, height: 720 } });
  await useSlowPolling(p, { list_ms: 600000, tail_ms: 600000 });
  await openList(p);
  await p.locator('.action-toolbar').waitFor();
  await expectInspector(p, true);
  const group = hashOf(p);
  check(!group.startsWith('#/a/'), `the preview is not implicit: ${group}`);
  await p.click('#details-previous');
  await until('preview Previous run pushes a stored Timeline', () => hashOf(p) === stored('run-6'));
  await textUntil(p, '#banner-stored', 'stored', 'stored banner from a preview');
  check(JSON.stringify(await p.evaluate(() => history.state?.yinzLineage)) === JSON.stringify({ id: AGENT_ID, run: 'run-7', archive: 'run-6' }),
    'preview lineage');
  await p.goBack();
  await until('Back to the preview', async () => hashOf(p) === group && await exists(p, '.action-toolbar'));
  await expectInspector(p, true, 'preview after Back');
  const previewIndex = await p.evaluate(() => history.state.yinzIndex);
  await holdResponse(p, '/api/agent/dupe');
  await p.click('#toolbar-dupe');
  await waitForHeldResponse(p);
  await p.click('#details-latest');
  await until('Latest promotes the preview', () => hashOf(p) === detailHash());
  check(await p.evaluate(() => history.state.yinzIndex) === previewIndex + 1, 'Latest from a preview did not push one entry');
  await nextFrame(p);
  check(await p.getAttribute('#toolbar-dupe', 'aria-busy') === 'true', 'Latest dropped the pending toolbar Dupe');
  await releaseResponse(p);
  await textUntil(p, '.banners', 'Waiting for codex', 'Dupe wait after Latest');
  check(pfx.count('/api/agent/dupe') === 1, 'Latest posted the Dupe again');
  await p.goBack();
  await until('Back returns to the preview', () => hashOf(p) === group);
}

async function rightInspectorBookmarks(open) {
  const { page, fx } = await open({ viewport: { width: 1440, height: 720 } });
  const details = detailHash('run-7', 'details');
  await openDetail(page, details);
  await wideTimeline(page, 'tab=details shows Timeline at 1440px');
  await expectInspector(page, true);
  await textUntil(page, '#details', 'Run: run-7', 'bookmark details');
  check(hashOf(page) === details, 'the bookmark URL was rewritten');
  // A user close sticks until another entry, then Back reopens it.
  await setInspector(page, false);
  await page.evaluate((hash) => { location.hash = hash; }, detailHash());
  await wideTimeline(page, 'plain Timeline entry');
  await expectInspector(page, false, 'a plain entry keeps the user close');
  await page.goBack();
  await until('Back to the details entry', () => hashOf(page) === details);
  await expectInspector(page, true, 'Back into a details entry reopens the inspector');
  // Phones render the Details tab for the same URL.
  await page.setViewportSize({ width: 390, height: 844 });
  await until('phone Details tab', () => exists(page, '#tab-details[aria-selected="true"]'));
  await textUntil(page, '#details', 'Run: run-7', 'phone details');
  check(await exists(page, '#detail-information-toggle') && !await exists(page, '#inspector-toggle') && !await exists(page, '#detail-inspector'),
    'the phone detail rendered the inspector');
  await page.setViewportSize({ width: 1280, height: 720 });
  await wideTimeline(page, 'back to 1280px');
  await expectInspector(page, true, 'returning to 1280px reopens the inspector');
  // The drawer opens for a bookmark without moving focus; the toggle does move it.
  await page.setViewportSize({ width: 1024, height: 720 });
  await expectInspector(page, true, 'a tier crossing with tab=details opens the drawer');
  const focusOutside = () => page.evaluate(() => !document.getElementById('detail-inspector').contains(document.activeElement));
  check(await focusOutside(), 'the automatic drawer took focus on a tier crossing');
  await openDetail(page, details);
  await expectInspector(page, true, 'a tab=details load at 1024px opens the drawer');
  check(await focusOutside(), 'the automatic drawer took focus on load');
  await page.evaluate((hash) => { location.hash = hash; }, detailHash());
  await setInspector(page, false);
  const before = await activeId(page);
  await page.goBack();
  await until('Back to the details entry at 1024px', () => hashOf(page) === details);
  await expectInspector(page, true, 'Back into a details entry opens the drawer');
  check(await focusOutside() && await activeId(page) === before, 'the automatic drawer moved focus on Back');
  // Typing into a control the automatic drawer covers closes it; a lone modifier does not.
  await setInspector(page, false);
  await page.goForward();
  await until('Forward to the plain entry at 1024px', () => hashOf(page) === detailHash());
  await page.focus('#composer-input');
  await page.goBack();
  await until('Back to the details entry with the composer focused', () => hashOf(page) === details);
  await expectInspector(page, true, 'Back with the composer focused opens the drawer');
  check(await activeId(page) === 'composer-input', 'the automatic drawer moved focus from the composer');
  await page.keyboard.press('Shift');
  await expectInspector(page, true, 'a lone modifier keeps the automatic drawer open');
  await page.keyboard.press('x');
  await expectInspector(page, false, 'typing into the covered composer closes the drawer');
  check(await activeId(page) === 'composer-input' && await page.inputValue('#composer-input') === 'x',
    'the keystroke that closed the drawer did not reach the composer');
  await focusNotObscured(page, 'composer after typing');
  await page.fill('#composer-input', '');
  await page.click('#inspector-toggle');
  await expectInspector(page, true);
  check(await activeId(page) === 'inspector-tab-info', 'the toggle did not move focus into the drawer');
  // A retarget replacing an explicit details entry keeps the user's close.
  await page.setViewportSize({ width: 1100, height: 720 });
  check(hashOf(page) === details, 'the 1100px check left the details entry');
  await expectInspector(page, true, 'a tab=details entry at 1100px opens the column');
  await setInspector(page, false);
  fx.retarget = true;
  await fixturePoll(page, fx);
  await textUntil(page, '#banner-retargeted', 'new run', 'retarget on the details entry');
  await until('the retarget replaces the details entry', () => hashOf(page) === detailHash('run-7b', 'details'));
  await expectInspector(page, false, 'a retarget keeps the closed column closed');
  await fixturePoll(page, fx);
  await expectInspector(page, false, 'a later poll keeps the closed column closed');
}

async function rightInspectorDrawer(open) {
  const { page, fx } = await open({ viewport: { width: 720, height: 720 } });
  fx.header = 'file';
  await page.route((url) => url.origin === ORIGIN && url.pathname === '/api/file', (route) =>
    route.fulfill({ status: 200, json: { text: 'Header guide contents', truncated: false } }));
  await openDetail(page);
  await page.locator('.action-toolbar').waitFor();
  const step = async (where) => focusNotObscured(page, where);
  for (const width of [720, 1024]) {
    await page.setViewportSize({ width, height: 720 });
    const at = `${width}px`;
    await expectInspector(page, false, `${at}: closed by default`);
    await page.click('#inspector-toggle');
    await expectInspector(page, true, `${at}: toggle opens the drawer`);
    check(await activeId(page) === 'inspector-tab-info', `${at}: the drawer did not focus the Info tab`);
    check(!await exists(page, '#inspector-skip'), `${at}: the drawer offers Go to inspector`);
    await step(`${at} opened`);
    await noHorizontalOverflow(page, `${at} drawer`);
    await page.keyboard.press('Escape');
    await expectInspector(page, false, `${at}: Escape closes the drawer`);
    check(await activeId(page) === 'inspector-toggle', `${at}: Escape did not return focus to the toggle`);
    await step(`${at} Escape`);
    await page.click('#inspector-toggle');
    await expectInspector(page, true);
    check(await page.locator('#inspector-close').evaluate((el) => {
      const r = el.getBoundingClientRect();
      const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return (hit === el || el.contains(hit)) && r.width >= 44 && r.height >= 44 && r.right >= innerWidth - 12 && r.top <= 12;
    }), `${at}: #inspector-close is not a reachable top-right control`);
    await page.click('#inspector-close');
    await expectInspector(page, false, `${at}: #inspector-close closes the drawer`);
    check(await activeId(page) === 'inspector-toggle', `${at}: close did not return focus to the toggle`);
    await page.click('#inspector-toggle');
    await expectInspector(page, true);
    const title = await page.locator('.detail-summary .header-title').boundingBox();
    await page.mouse.click(title.x + 12, title.y + title.height / 2);
    await expectInspector(page, false, `${at}: outside pointerdown closes the drawer`);
    // Focus leaving the non-modal drawer closes it, so it never covers the focus.
    await page.click('#inspector-toggle');
    await expectInspector(page, true);
    await page.keyboard.press('Shift+Tab');
    await expectInspector(page, false, `${at}: Shift+Tab out of the drawer closes it`);
    check(await page.evaluate(() => !document.getElementById('detail-inspector').contains(document.activeElement)
      && document.activeElement !== document.body), `${at}: Shift+Tab focus`);
    await step(`${at} Shift+Tab`);
    await page.click('#inspector-toggle');
    await expectInspector(page, true);
    await page.focus('#details-latest');
    await page.keyboard.press('Tab');
    const inside = await page.evaluate(() => document.getElementById('detail-inspector').contains(document.activeElement)
      || document.activeElement === document.body);
    if (inside) await expectInspector(page, true, `${at}: Tab within the drawer keeps it open`);
    else await expectInspector(page, false, `${at}: Tab out of the drawer closes it`);
    await step(`${at} Tab`);
    await setInspector(page, true);
    await page.focus('#inspector-toggle');
    await expectInspector(page, false, `${at}: focus on the covered toggle closes the drawer`);
    check(await activeId(page) === 'inspector-toggle', `${at}: the toggle lost focus`);
    await step(`${at} toggle focus`);
    // A sheet opened from the drawer sits above it and returns focus into it.
    await page.click('#inspector-toggle');
    await expectInspector(page, true);
    for (const dismiss of ['close', 'backdrop', 'Escape']) {
      await page.click('#header-file-link');
      await textUntil(page, '#sheet-file pre', 'Header guide contents', `${at}: file sheet from the drawer`);
      await expectInspector(page, true, `${at}: the sheet left the drawer open`);
      if (dismiss === 'close') await page.locator('#sheet-file').getByRole('button', { name: 'Close', exact: true }).click();
      else if (dismiss === 'backdrop') await page.mouse.click(4, 4);
      else await page.keyboard.press('Escape');
      await until(`${at}: ${dismiss} closes the sheet`, async () => !await exists(page, '#sheet-file'));
      await expectInspector(page, true, `${at}: ${dismiss} on the sheet kept the drawer open`);
      await until(`${at}: ${dismiss} returns focus to the link`, async () => await activeId(page) === 'header-file-link');
      await step(`${at} sheet ${dismiss}`);
    }
    await page.focus('#inspector-tab-info');
    for (const scheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme: scheme });
      await detailContrast(page, `${at} drawer ${scheme}`, '#detail-inspector');
    }
    await page.emulateMedia({ colorScheme: 'light' });
    await page.keyboard.press('Escape');
    await expectInspector(page, false);
  }
  // The column follows the detail in tab order, so the keyboard reaches it from
  // the toggle: opening moves focus in, Go to inspector enters an open column and
  // Escape returns to the toggle. It does not overlay, so leaving keeps it open.
  for (const width of [1100, 1440]) {
    const at = `${width}px column`;
    await page.setViewportSize({ width, height: 720 });
    await expectInspector(page, width >= 1280, `${at}: default`);
    if (width >= 1280) {
      await page.focus('#inspector-toggle');
    } else {
      check(!await exists(page, '#inspector-skip'), `${at}: the closed column offers Go to inspector`);
      await page.focus('#inspector-toggle');
      await page.keyboard.press('Enter');
      await expectInspector(page, true, `${at}: Enter on the toggle opens the column`);
      check(await activeId(page) === 'inspector-tab-info', `${at}: opening did not focus the Info tab`);
      await step(`${at} opened`);
      await page.keyboard.press('Escape');
      await expectInspector(page, true, `${at}: Escape keeps the column open`);
      check(await activeId(page) === 'inspector-toggle', `${at}: Escape did not return focus to the toggle`);
    }
    await page.keyboard.press('Tab');
    check(await activeId(page) === 'inspector-skip', `${at}: Tab from the toggle did not reach Go to inspector`);
    check(await page.locator('#inspector-skip').evaluate((el) => {
      const r = el.getBoundingClientRect();
      return r.width >= 44 && r.height >= 32 && el.textContent === 'Go to inspector';
    }), `${at}: Go to inspector is not a visible control while focused`);
    await step(`${at} Go to inspector`);
    await noClippedControls(page, `${at} Go to inspector`);
    await page.keyboard.press('Enter');
    check(await activeId(page) === 'inspector-tab-info', `${at}: Go to inspector did not focus the Info tab`);
    await expectInspector(page, true);
    await page.keyboard.press('Shift+Tab');
    await expectInspector(page, true, `${at}: Shift+Tab out of the column keeps it open`);
    await step(`${at} Shift+Tab`);
  }
  // Focus inside the drawer across a tier change lands on the toggle or the page.
  await page.setViewportSize({ width: 1024, height: 720 });
  await page.click('#inspector-toggle');
  await expectInspector(page, true);
  await page.setViewportSize({ width: 1100, height: 720 });
  await expectInspector(page, false, '1100px resets the drawer to a closed column');
  await until('focus moves to the toggle at 1100px', async () => await activeId(page) === 'inspector-toggle');
  await page.setViewportSize({ width: 1024, height: 720 });
  await page.click('#inspector-toggle');
  await expectInspector(page, true);
  await page.setViewportSize({ width: 719, height: 720 });
  await until('focus moves to the phone detail', () => page.evaluate(() => document.activeElement?.matches('main.detail-page')));
  check(!await exists(page, '#detail-inspector'), 'the phone detail kept the inspector');
}

// ---------------------------------------------------------------------------------------
// Inspector workbench: Reader, Keys and Prompts tabs at 720px and wider.
// Scenario names keep 'Reader' capitalized so the lowercase 'reader' filter
// selects only the phone reader scenarios.

const INSPECTOR_TABS = 'inspector-tab-info,inspector-tab-reader,inspector-tab-keys,inspector-tab-prompts';
const KEYS_GONE = 'The agent changed or disappeared. The keys were not sent.';
const keysInPanel = (page) => page.locator('#inspector-panel-keys .key-grid .quick-key');

async function inspectorTabSelected(page, id, what) {
  await until(what, () => page.evaluate((id) => {
    const aside = document.getElementById('detail-inspector');
    return !!aside && !aside.hidden && document.getElementById(`inspector-tab-${id}`)?.getAttribute('aria-selected') === 'true'
      && !!document.getElementById(`inspector-panel-${id}`);
  }, id));
}

/**
 * Raise the GET timeout far past `until`'s wait, so the timeout cannot abort a
 * held read and only the page's own abort satisfies heldAborted. Call before opening.
 */
async function holdPastGetTimeout(page) {
  await page.addInitScript(() => {
    document.addEventListener('readystatechange', () => {
      const node = document.getElementById('yinz-config');
      if (document.readyState === 'interactive' && node) {
        const config = JSON.parse(node.textContent);
        node.textContent = JSON.stringify({ ...config, timeouts: { ...config.timeouts, get_ms: 120000 } });
      }
    });
  });
}

/** The page aborted a held request: Firefox fails it with NS_BINDING_ABORTED (a fulfill still resolves). */
async function heldAborted(route, what) {
  await until(what, () => /NS_BINDING_ABORTED/.test(route.request().failure()?.errorText || ''));
}

/** Tab through the Keys pad until the given quick key has focus. */
async function tabToKey(page, key) {
  for (let i = 0; i < 30; i += 1) {
    if (await page.evaluate((k) => document.activeElement?.dataset?.key === k, key)) return;
    await page.keyboard.press('Tab');
  }
  check(false, `keyboard focus never reached the ${key} key`);
}

async function noSheets(page, where) {
  check(!(await exists(page, '.sheet-layer, .sheet-backdrop')), `${where}: a modal sheet or backdrop is open`);
}

/** The Term status row holds 'All 19 keys →' without wrapping the key row or scrolling the status region. */
async function termAllKeysFits(page, where) {
  const r = await page.evaluate(() => {
    const control = document.getElementById('term-all-keys');
    const status = document.querySelector('.screen-status');
    const feedback = document.querySelector('.screen-feedback');
    const keys = [...document.querySelectorAll('.screen-keys .quick-key')];
    const c = control?.getBoundingClientRect();
    const f = feedback?.getBoundingClientRect();
    return {
      text: control?.textContent, inStatus: !!control && !!status?.contains(control),
      inKeys: !!document.querySelector('.screen-keys #term-all-keys'),
      visible: !!c && c.width > 0 && c.left >= f.left - 1 && c.right <= f.right + 1,
      feedback: feedback ? [feedback.scrollHeight, feedback.clientHeight] : null,
      rows: new Set(keys.map((k) => k.offsetTop)).size, keys: keys.length,
    };
  });
  check(r.text === 'All 19 keys →' && r.inStatus && !r.inKeys && r.visible && r.feedback && r.feedback[0] <= r.feedback[1]
    && r.keys > 0 && r.rows === 1, `${where}: 'All 19 keys →' does not fit the Term status row: ${JSON.stringify(r)}`);
}

async function workbenchReaderColumn(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  fx.readerHtml = '<p>The complete message text with a <a href="#" data-file-path="docs/guide.md">Reader guide</a>.</p>';
  const files = [];
  await page.route((url) => url.origin === ORIGIN && url.pathname === '/api/file', (route) => {
    const body = route.request().postDataJSON();
    files.push(body);
    return route.fulfill({ status: 200, json: { text: `File from ${body?.run}`, truncated: false } });
  });
  await holdPastGetTimeout(page);
  // A tab=details entry shows Info even after the kept view selected the Reader.
  await openDetail(page, detailHash('run-7', 'details'));
  await expectInspector(page, true, 'the details entry opens Info');
  check(await page.locator('#detail-inspector [role="tab"]').evaluateAll((tabs) => tabs.map((t) => t.id).join()) === INSPECTOR_TABS,
    'the inspector does not offer Info | Reader | Keys | Prompts');
  await page.evaluate((hash) => { location.hash = hash; }, detailHash());
  await wideTimeline(page, 'plain Timeline entry');
  await page.click('#inspector-tab-reader');
  await textUntil(page, '#inspector-panel-reader', 'read it here', 'empty Reader hint');
  check(!(await exists(page, '#inspector-tab-reader .inspector-tab-dot')), 'the empty Reader shows a dot');

  await page.locator('.event-read').scrollIntoViewIfNeeded();
  await nextFrame(page);
  const anchor = await timelineAnchor(page);
  await page.click('.event-read');
  await inspectorReaderReady(page, 'complete message text', 'event Reader in the column');
  await noSheets(page, 'event Reader');
  await sameAnchor(page, anchor, 'the Reader opens beside the conversation');
  check(await page.evaluate(() => {
    const timeline = document.getElementById('timeline').getBoundingClientRect();
    const aside = document.getElementById('detail-inspector').getBoundingClientRect();
    return timeline.width > 0 && timeline.right <= aside.left + 1;
  }), 'the Reader column overlaps the timeline');
  check(await page.locator('.timeline-item-active .event-read[aria-current="true"]').count() === 1, 'the read message is not marked active');
  check(await textOf(page, '#inspector-tab-reader') === 'Reader, has content' && await exists(page, '#inspector-tab-reader .inspector-tab-dot'),
    'the Reader tab shows no content indicator');
  await textUntil(page, '#inspector-reader-heading', 'Agent', 'Reader heading names the event');
  await detailContrast(page, 'Reader column', '#detail-inspector');

  // A file link inside the Reader opens the preview with the Reader item's run.
  await page.locator('#inspector-panel-reader').getByRole('link', { name: 'Reader guide' }).click();
  await textUntil(page, '#sheet-file pre', 'File from run-7', 'preview from the Reader');
  check(await page.evaluate(() => {
    const backdrop = document.querySelector('#sheet-file').closest('.sheet-layer').querySelector('.sheet-backdrop');
    // Some engines make an inline-size container the containing block for fixed sheets.
    for (let el = backdrop.parentElement; el; el = el.parentElement) {
      if (getComputedStyle(el).containerType !== 'normal') return false;
    }
    const box = backdrop.getBoundingClientRect();
    return box.left === 0 && box.top === 0 && box.right === innerWidth && box.bottom === innerHeight
      && ['.list-page', '#detail-inspector'].every((selector) => {
        const { left, top, width, height } = document.querySelector(selector).getBoundingClientRect();
        return document.elementFromPoint(left + width / 2, top + height / 2) === backdrop;
      });
  }), 'the file preview must cover the viewport and block clicks on the list and Inspector');
  await page.keyboard.press('Escape');
  await until('preview closes back to the Reader link', async () => !(await exists(page, '#sheet-file'))
    && await page.evaluate(() => document.activeElement?.dataset?.filePath === 'docs/guide.md'));
  check(files.length === 1 && files[0].run === 'run-7' && files[0].path === 'docs/guide.md', 'the Reader preview used the wrong run');
  check(fx.count('/api/event', 'GET') === 1, 'the preview refetched the Reader');

  await page.locator('.tools-group').scrollIntoViewIfNeeded();
  await page.click('.tools-group');
  await inspectorReaderReady(page, 'tool call: cargo test', 'tools Reader in the column');
  check(await page.locator('.timeline-item-active').count() === 1
    && await page.locator('.timeline-item-active .tools-group[aria-current="true"]').count() === 1, 'the active mark did not move to the tools group');
  await page.click('#reader-more');
  await textUntil(page, '#inspector-panel-reader', 'older tool record', 'Load older records in the Reader');
  check(!(await exists(page, '#reader-more')), 'the Reader offers more after the last page');
  check(fx.count('/api/tools', 'GET') === 2, 'the tools Reader did not page exactly once');

  await page.click('#reader-clear');
  await until('Clear empties the Reader and focuses its tab', async () => await activeId(page) === 'inspector-tab-reader'
    && ((await textOf(page, '#inspector-panel-reader')) || '').includes('read it here'));
  check(!(await exists(page, '#inspector-tab-reader .inspector-tab-dot, .timeline-item-active, [aria-current="true"].tools-group')),
    'Clear left the dot or the active mark');

  // A failed first read is retried by choosing the same item again. The event
  // goes last, so the tools item below is a new choice.
  for (const [opener, path, text] of [['.tools-group', '/api/tools', 'tool call: cargo test'], ['.event-read', '/api/event', 'complete message text']]) {
    const reads = fx.count(path, 'GET');
    fx.fail.set(path, { mode: 'reply', times: 1, status: 503, body: { error: { code: 'unavailable', message: 'Reader unavailable' } } });
    await page.click(opener);
    await until(`${path}: the failed first read shows its error`, () => exists(page, '#inspector-panel-reader [role="alert"]'));
    await page.click(opener);
    await inspectorReaderReady(page, text, `${path}: choosing the item again retries the read`);
    check(!(await exists(page, '#inspector-panel-reader [role="alert"]')) && fx.count(path, 'GET') === reads + 2,
      `${path}: the retry did not request the item exactly once more`);
  }

  // Switching items aborts the first read; its late reply is never applied.
  fx.fail.set('/api/tools', { mode: 'hold', times: 1 });
  await page.click('.tools-group');
  await until('the tools read is held', () => fx.held.length === 1);
  const heldTools = fx.held.shift();
  await page.click('.event-read');
  await inspectorReaderReady(page, 'complete message text', 'the second item replaces the first');
  await heldAborted(heldTools, 'switching items aborts the held tools read');
  await heldTools.fulfill({ status: 200, json: { header: 'Tools', markdown: '', tool: '', html: '<pre>late tool reply</pre>',
    page: { events: [], navigation: {} } } });
  await idle(page);
  await nextFrame(page);
  check(!((await textOf(page, '#inspector-panel-reader')) || '').includes('late tool reply'), 'a stale Reader reply was applied');

  await page.goBack();
  await expectInspector(page, true, 'Back into the details entry shows Info');
}

async function workbenchReaderDrawer(open) {
  const { page, fx } = await open({ viewport: { width: 1024, height: 720 } });
  await openDetail(page);
  await expectInspector(page, false, 'the drawer starts closed');
  await page.locator('.tools-group').scrollIntoViewIfNeeded();
  await page.click('.tools-group');
  await inspectorReaderReady(page, 'tool call: cargo test', 'a timeline opener opens the drawer on Reader');
  await noSheets(page, 'drawer Reader');
  const reads = fx.count('/api/tools', 'GET');
  const title = await page.locator('.detail-summary .header-title').boundingBox();
  await page.mouse.click(title.x + 12, title.y + title.height / 2);
  await expectInspector(page, false, 'an outside click closes the drawer');
  await page.click('#inspector-toggle');
  await inspectorTabSelected(page, 'reader', 'the toggle reopens the drawer on Reader');
  await textUntil(page, '#inspector-panel-reader', 'tool call: cargo test', 'the reopened Reader keeps its content');
  check(await activeId(page) === 'inspector-tab-reader', 'reopening did not focus the Reader tab');
  check(fx.count('/api/tools', 'GET') === reads, 'reopening the drawer requested the first page again');
  await page.keyboard.press('Escape');
  await expectInspector(page, false, 'Escape closes the drawer');
}

async function workbenchKeys(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await openDetail(page);
  const posts = () => fx.bodies('/api/agent/keys');
  await page.click('#toolbar-keys');
  await keysTabReady(page, 'Send keys opens the Keys tab');
  check(await page.getAttribute('#toolbar-keys', 'aria-expanded') === 'true' && await page.getAttribute('#toolbar-keys', 'aria-haspopup') === null,
    'Send keys does not describe the inspector it opens');
  check(await page.getAttribute('#keys-mode-sequence', 'aria-pressed') === 'true', 'Keys does not default to Sequence');
  check(await keysInPanel(page).evaluateAll((keys) => keys.map((k) => k.dataset.key).join()) === 'esc,enter,tab,up,down,left,right,backspace,y,n,1,2,3,4,5,6,7,8,9',
    'the Keys tab does not offer the 19 allowlisted keys');
  await noSheets(page, 'Keys tab');
  // Sequence: at most eight keys, a preview, Clear and one explicit Send.
  for (const k of ['esc', 'enter', 'tab', 'up', 'down', 'left', 'right', 'backspace']) await page.click(`#inspector-panel-keys .quick-key[data-key="${k}"]`);
  check(await textOf(page, '#keys-sequence') === 'Esc Enter Tab ↑ ↓ ← → ⌫', 'the sequence preview is wrong');
  // A full sequence keeps its keys focusable (aria-disabled) and refuses a ninth.
  check(await keysInPanel(page).evaluateAll((keys) => keys.every((k) => !k.disabled && k.getAttribute('aria-disabled') === 'true')),
    'a full sequence does not lock its keys in the tab order');
  await page.locator('#inspector-panel-keys .quick-key[data-key="y"]').click({ force: true });
  await nextFrame(page);
  check(await textOf(page, '#keys-sequence') === 'Esc Enter Tab ↑ ↓ ← → ⌫', 'a ninth key is accepted');
  await page.click('#keys-clear');
  await textUntil(page, '#keys-sequence', 'No keys selected', 'Clear empties the sequence');
  await idle(page);
  check(posts().length === 0, 'building a sequence sent keys');
  await page.click('#inspector-panel-keys .quick-key[data-key="y"]');
  await page.click('#inspector-panel-keys .quick-key[data-key="n"]');
  await page.click('#keys-send');
  await textUntil(page, '#keys-result', 'keys delivered', 'sequence result');
  check(!(await exists(page, '#keys-result img')), 'the key result became markup');
  check(JSON.stringify(posts()) === JSON.stringify([{ agent: REF7, keys: ['y', 'n'] }]), 'the sequence payload changed');
  check(await textOf(page, '#keys-sequence') === 'No keys selected', 'a delivered sequence was kept');
  // Instant: one request per press, exactly one key each.
  await page.click('#keys-mode-instant');
  check(await page.getAttribute('#keys-mode-instant', 'aria-pressed') === 'true' && !(await exists(page, '#keys-sequence, #keys-send')),
    'Instant mode kept the sequence controls');
  await page.click('#inspector-panel-keys .quick-key[data-key="1"]');
  await until('first instant key', () => posts().length === 2);
  await until('keys enabled after the first instant key', () => keysInPanel(page).first().isEnabled());
  await page.click('#inspector-panel-keys .quick-key[data-key="esc"]');
  await until('second instant key', () => posts().length === 3);
  await idle(page);
  check(JSON.stringify(posts().slice(1)) === JSON.stringify([{ agent: REF7, keys: ['1'] }, { agent: REF7, keys: ['esc'] }]),
    'Instant mode did not send one key per press');
  await page.click('#keys-mode-sequence');

  // Term's 'All 19 keys →' opens the same tab.
  await page.click('#tab-term');
  await terminalFits(page);
  await page.click('#inspector-tab-info');
  check(await page.getAttribute('#term-all-keys', 'aria-expanded') === 'false', 'All 19 keys claims the Keys tab is shown');
  await page.click('#term-all-keys');
  await keysTabReady(page, "Term's All 19 keys opens the Keys tab");
  check(await page.getAttribute('#term-all-keys', 'aria-expanded') === 'true', 'All 19 keys does not report the shown Keys tab');
  await termAllKeysFits(page, '1280px column');
  // The narrowest split center: 720px with the default quick keys.
  await page.setViewportSize({ width: 720, height: 720 });
  await terminalFits(page);
  await termAllKeysFits(page, '720px split');
  await page.click('#term-all-keys');
  await keysTabReady(page, 'All 19 keys opens the drawer on Keys');
  await page.click('#inspector-panel-keys .quick-key[data-key="y"]');
  await textUntil(page, '#keys-sequence', 'y', 'a sequence in the drawer');

  // The agent going away disables the pad and clears the sequence.
  fx.gone = true;
  await fixturePoll(page, fx);
  await until('the pad is disabled and cleared', async () => await keysInPanel(page).evaluateAll((keys) => keys.length === 19 && keys.every((k) => k.disabled))
    && await textOf(page, '#keys-sequence') === 'No keys selected' && await exists(page, '#keys-unavailable'));
  check(!(await exists(page, '#keys-result')), 'an unavailable pad kept a result');
  await noSheets(page, 'unavailable Keys');

  // Keyboard sends keep focus on the pressed control while busy and after the
  // reply, so the next keystroke stays in the 1024px drawer instead of closing it.
  const { page: kb, fx: kfx } = await open({ viewport: { width: 1024, height: 720 } });
  await openDetail(kb);
  await expectInspector(kb, false, 'the 1024px drawer starts closed');
  await kb.click('#toolbar-keys');
  await keysTabReady(kb, 'Send keys opens the drawer on Keys');
  await tabUntil(kb, 'keys-mode-instant', { max: 6 });
  await kb.keyboard.press('Enter');
  await until('Instant chosen from the keyboard', async () => await kb.getAttribute('#keys-mode-instant', 'aria-pressed') === 'true');
  await tabToKey(kb, '1');
  kfx.fail.set('/api/agent/keys', { mode: 'hold', times: 1 });
  await kb.keyboard.press('Enter');
  await until('a keyboard Instant key in flight', () => kfx.held.length === 1);
  await until('the busy pad keeps focus on the pressed key', () => kb.evaluate(() => document.activeElement?.dataset?.key === '1'
    && document.activeElement.getAttribute('aria-disabled') === 'true' && !document.activeElement.disabled));
  // Refused while busy: never queued or replayed.
  await kb.keyboard.press('Enter');
  await kfx.held.shift().fulfill({ status: 200, json: { response: { outcome: 'ok', acknowledged: true, message: 'keys delivered' } } });
  await textUntil(kb, '#keys-result', 'keys delivered', 'the held Instant key is confirmed');
  check(await kb.evaluate(() => document.activeElement?.dataset?.key === '1' && document.activeElement.getAttribute('aria-disabled') === null),
    'the reply left keyboard focus off the pressed key');
  await kb.keyboard.press('Enter');
  await until('a second keyboard Instant key', () => kfx.bodies('/api/agent/keys').length === 2);
  await idle(kb);
  check(JSON.stringify(kfx.bodies('/api/agent/keys')) === JSON.stringify([{ agent: REF7, keys: ['1'] }, { agent: REF7, keys: ['1'] }]),
    'keyboard Instant presses were queued or lost');
  await inspectorTabSelected(kb, 'keys', 'keyboard Instant presses keep the drawer open');
  // Sequence: Send keeps focus once the delivered sequence clears.
  await tabUntil(kb, 'keys-mode-sequence', { max: 20, shift: true });
  await kb.keyboard.press('Enter');
  await tabToKey(kb, 'y');
  await kb.keyboard.press('Enter');
  await textUntil(kb, '#keys-sequence', 'y', 'a keyboard sequence');
  await tabUntil(kb, 'keys-send', { max: 20 });
  await kb.keyboard.press('Enter');
  await textUntil(kb, '#keys-sequence', 'No keys selected', 'the keyboard sequence is delivered');
  check(await activeId(kb) === 'keys-send' && await kb.getAttribute('#keys-send', 'aria-disabled') === 'true',
    'the delivered sequence left keyboard focus off Send');
  await kb.keyboard.press('Shift+Tab');
  await inspectorTabSelected(kb, 'keys', 'keyboard focus after Send stays in the drawer');
  check(await activeId(kb) === 'keys-clear', 'Shift+Tab from Send left the pad');
  check(JSON.stringify(kfx.bodies('/api/agent/keys').at(-1)) === JSON.stringify({ agent: REF7, keys: ['y'] }), 'the keyboard sequence payload changed');
}

async function workbenchKeysTargetChanged(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await openDetail(page);
  await page.click('#toolbar-keys');
  await keysTabReady(page, 'Keys tab');
  const replies = {
    409: { mode: 'reply', times: 1, status: 409, body: { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } } },
    outcome: { mode: 'reply', times: 1, status: 200, body: { response: { outcome: 'target_changed', message: 'changed' } } },
  };
  for (const [mode, reply] of [['sequence', '409'], ['instant', 'outcome'], ['sequence', 'outcome'], ['instant', '409']]) {
    await page.click(`#keys-mode-${mode}`);
    // A delivered key first, so the message below comes from this attempt.
    await page.click('#inspector-panel-keys .quick-key[data-key="1"]');
    if (mode === 'sequence') await page.click('#keys-send');
    await textUntil(page, '#keys-result', 'keys delivered', `${mode} ${reply}: a delivered key first`);
    fx.fail.set('/api/agent/keys', { ...replies[reply] });
    const reads = fx.count('/api/history');
    const sent = fx.count('/api/agent/keys');
    await page.click('#inspector-panel-keys .quick-key[data-key="y"]');
    if (mode === 'sequence') await page.click('#keys-send');
    await textUntil(page, '#keys-result', KEYS_GONE, `${mode} ${reply}: message`);
    await textUntil(page, '#toast', KEYS_GONE, `${mode} ${reply}: toast`);
    await until(`${mode} ${reply}: the target is read again`, () => fx.count('/api/history') > reads);
    await idle(page);
    check(fx.count('/api/agent/keys') === sent + 1, `${mode} ${reply}: the keys were retried`);
    check(await keysInPanel(page).first().isEnabled(), `${mode} ${reply}: the live target's pad was disabled`);
    if (mode === 'sequence') await page.click('#keys-clear');
  }

  // A scoped peer is rejected: the pad is disabled and cleared under the banner.
  const peerContext = await open({ viewport: { width: 1280, height: 800 } });
  const peerPage = peerContext.page;
  const pfx = peerContext.fx;
  const peer = { ...peerDetailRows(pfx).published, run: '' };
  pfx.rows = [peer];
  await openList(peerPage);
  await peerPage.locator(cardSelector(peer.id) + ' .agent-open-area').click();
  await until('peer verified', () => peerPage.locator('#composer-input').isEnabled());
  for (const [mode, reply] of [['sequence', 'outcome'], ['instant', '409']]) {
    if (mode === 'instant') {
      await peerPage.locator(cardSelector(peer.id) + ' .agent-open-area').click();
      await until('peer verified again', () => peerPage.locator('#composer-input').isEnabled());
    }
    await peerPage.click('#toolbar-keys');
    await keysTabReady(peerPage, `peer Keys tab (${mode})`);
    await peerPage.click(`#keys-mode-${mode}`);
    pfx.fail.set('/api/agent/keys', { ...replies[reply] });
    await peerPage.click('#inspector-panel-keys .quick-key[data-key="y"]');
    if (mode === 'sequence') await peerPage.click('#keys-send');
    await textUntil(peerPage, '#toast', KEYS_GONE, `peer ${mode} ${reply}: toast`);
    await textUntil(peerPage, '.detail-page .banners', 'The peer could not be verified', `peer ${mode} ${reply}: rejection banner`);
    await until(`peer ${mode} ${reply}: disabled, cleared pad`, async () =>
      await keysInPanel(peerPage).evaluateAll((keys) => keys.length === 19 && keys.every((k) => k.disabled))
      && !(await exists(peerPage, '#keys-result')) && (mode === 'instant' || await textOf(peerPage, '#keys-sequence') === 'No keys selected'));
    await noSheets(peerPage, `peer ${mode} ${reply}`);
  }
}

async function workbenchPrompts(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await openDetail(page);
  for (const width of [1280, 1024]) {
    const at = `${width}px`;
    await page.setViewportSize({ width, height: 800 });
    await page.fill('#composer-input', 'Existing draft');
    await page.click('#composer-prompts');
    await until(`${at}: Prompts opens focused on the filter`, async () => await page.locator('#inspector-panel-prompts .prompt-item').count() === 2
      && await activeId(page) === 'prompts-filter');
    await noSheets(page, `${at} Prompts`);
    check(await page.getAttribute('#composer-prompts', 'aria-expanded') === 'true'
      && await page.getAttribute('#composer-prompts', 'aria-controls') === 'detail-inspector'
      && await page.getAttribute('#composer-prompts', 'aria-haspopup') === null, `${at}: ☰ does not describe the inspector`);
    await page.fill('#prompts-filter', 'commit');
    await until(`${at}: live filter`, async () => await page.locator('#inspector-panel-prompts .prompt-item').count() === 1);
    await page.click('#inspector-panel-prompts .prompt-item');
    await until(`${at}: the pick appends on its own line and focuses the composer`, async () =>
      await valueOf(page, '#composer-input') === 'Existing draft\nCommit the change' && await activeId(page) === 'composer-input');
    if (width === 1280) {
      await inspectorTabSelected(page, 'prompts', 'the column stays open on Prompts');
      await page.click('#composer-prompts');
      await expectInspector(page, false, 'a second ☰ closes the column');
      // Keyboard ☰ uses the live state.
      await page.focus('#composer-prompts');
      await page.keyboard.press('Enter');
      await inspectorTabSelected(page, 'prompts', 'keyboard ☰ opens Prompts');
      await page.focus('#composer-prompts');
      await page.keyboard.press('Enter');
      await expectInspector(page, false, 'keyboard ☰ closes Prompts');
    } else {
      await expectInspector(page, false, 'focusing the composer closes the drawer');
      await page.click('#composer-prompts');
      await inspectorTabSelected(page, 'prompts', '☰ reopens the drawer on Prompts');
      await page.click('#composer-prompts');
      await expectInspector(page, false, 'a second ☰ closes the drawer');
      // A keyboard ☰ after pointer toggles reads the live state (no stale snapshot).
      await page.focus('#composer-prompts');
      await page.keyboard.press('Enter');
      await inspectorTabSelected(page, 'prompts', 'keyboard ☰ opens the drawer');
      check(await activeId(page) === 'prompts-filter', 'keyboard ☰ did not focus the filter');
      await page.keyboard.press('Escape');
      await expectInspector(page, false, 'Escape closes the Prompts drawer');
    }
  }
  check(fx.count('/api/agent/prompt') === 0, 'picking a prompt sent it');
  // The roomy column's default open shows the tab last selected in this view.
  await page.setViewportSize({ width: 1280, height: 800 });
  await inspectorTabSelected(page, 'prompts', 'the roomy column reopens on Prompts');
  check(await page.getAttribute('#composer-prompts', 'aria-expanded') === 'true', '☰ does not report the shown Prompts tab');
  // Blocked prompting disables ☰ and explains the tab.
  fx.live = { can_prompt: false, prompt_unavailable: 'No conversation ID' };
  await fixturePoll(page, fx);
  await until('☰ disabled and the tab explains why', async () => await page.locator('#composer-prompts').isDisabled()
    && ((await textOf(page, '#prompts-unavailable')) || '').includes('No conversation ID'));
  check(!(await exists(page, '#prompts-filter')), 'the blocked tab kept the picker');
}

async function workbenchAgentSwitch(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await holdPastGetTimeout(page);
  await openDetail(page);
  await page.click('#toolbar-keys');
  await keysTabReady(page, 'Keys tab');
  await page.click('#inspector-panel-keys .quick-key[data-key="y"]');
  await textUntil(page, '#keys-sequence', 'y', 'an unsent sequence');
  fx.fail.set('/api/event', { mode: 'hold', times: 1 });
  await page.click('.event-read');
  await until('the Reader read is held', () => fx.held.length === 1);
  const heldEvent = fx.held.shift();
  check(await exists(page, '#inspector-tab-reader .inspector-tab-dot'), 'the pending Reader shows no dot');
  await page.locator(`${cardSelector('live:dev:8')} .agent-open-area`).click();
  await textUntil(page, '#timeline', 'Stored run-8 message', 'switched to the other agent');
  await expectInspector(page, true, 'the switch selects Info');
  await heldAborted(heldEvent, 'the agent switch aborts the held Reader read');
  await heldEvent.fulfill({ status: 200, json: { header: 'Agent', markdown: '', tool: '', html: '<p>late event body</p>' } });
  await idle(page);
  check(!(await exists(page, '#inspector-tab-reader .inspector-tab-dot, .timeline-item-active')), 'the switch kept the Reader');
  await page.click('#inspector-tab-reader');
  await textUntil(page, '#inspector-panel-reader', 'read it here', 'the Reader is empty after the switch');
  check(!((await textOf(page, '#inspector-panel-reader')) || '').includes('late event body'), 'a late Reader reply was applied');
  await page.click('#inspector-tab-keys');
  await textUntil(page, '#keys-sequence', 'No keys selected', 'the switch cleared the sequence');

  fx.fail.set('/api/prompts', { mode: 'hold', times: 1 });
  await page.click('#composer-prompts');
  await until('the prompts read is held', () => fx.held.length === 1);
  const heldPrompts = fx.held.shift();
  await page.locator(`${cardSelector(AGENT_ID)} .agent-open-area`).click();
  await until('switched back', async () => hashOf(page).includes('run=run-7') && await page.locator('#composer-input').isEnabled());
  await heldAborted(heldPrompts, 'the agent switch aborts the held prompts read');
  await heldPrompts.fulfill({ status: 200, json: { prompts: [{ text: 'Late prompt', description: '' }] } });
  await idle(page);
  await page.click('#inspector-tab-prompts');
  await until('fresh prompts for this agent', () => page.locator('#inspector-panel-prompts .prompt-item').count().then((n) => n === 2));
  check(!((await textOf(page, '#inspector-panel-prompts')) || '').includes('Late prompt'), 'a late prompts reply was applied');
}

async function workbenchTierHandoff(open) {
  const { page, fx } = await open({ viewport: { width: 720, height: 720 } });
  fx.readerHtml = '<p>The complete message text with a <a href="#" data-file-path="docs/guide.md">Reader guide</a>.</p>';
  await page.route((url) => url.origin === ORIGIN && url.pathname === '/api/file', (route) =>
    route.fulfill({ status: 200, json: { text: 'Guide contents', truncated: false } }));
  await openDetail(page);
  const resize = (width) => page.setViewportSize({ width, height: 720 });
  const outside = async () => {
    const title = await page.locator('.detail-summary .header-title').boundingBox();
    await page.mouse.click(title.x + 12, title.y + title.height / 2);
    await expectInspector(page, false, 'an outside click closes the drawer');
  };

  // Keys: the unsent sequence moves into the phone sheet; Escape returns to More actions.
  await page.click('#toolbar-keys');
  await keysTabReady(page, 'Keys at 720px');
  await page.click('#keys-mode-instant');
  await page.click('#keys-mode-sequence');
  await page.click('#inspector-panel-keys .quick-key[data-key="y"]');
  await page.click('#inspector-panel-keys .quick-key[data-key="n"]');
  await resize(719);
  await sheetReady(page, 'sheet-keys', 'Keys hands off to the phone sheet');
  check(await textOf(page, '#sheet-keys #keys-sequence') === 'y n' && !(await exists(page, '#keys-mode-instant')),
    'the hand-off lost the sequence or kept Instant mode');
  await page.keyboard.press('Escape');
  await until('Escape returns to More actions', async () => !(await exists(page, '#sheet-keys')) && await activeId(page) === 'overflow-button');
  check(fx.count('/api/agent/keys') === 0, 'the hand-off sent keys');

  // Reader: the loaded tools pages move into the phone sheet without a new request.
  await resize(720);
  await page.locator('.tools-group').scrollIntoViewIfNeeded();
  await page.click('.tools-group');
  await inspectorReaderReady(page, 'tool call: cargo test', 'tools Reader at 720px');
  await page.click('#reader-more');
  await textUntil(page, '#inspector-panel-reader', 'older tool record', 'older records at 720px');
  const reads = fx.count('/api/tools', 'GET');
  await resize(719);
  await sheetReady(page, 'sheet-reader', 'the Reader hands off to the phone sheet');
  const sheetText = await textOf(page, '#sheet-reader');
  check(sheetText.includes('tool call: cargo test') && sheetText.includes('older tool record') && fx.count('/api/tools', 'GET') === reads,
    'the Reader hand-off lost pages or refetched');
  await page.keyboard.press('Escape');
  await until('Escape returns to More actions', async () => !(await exists(page, '#sheet-reader')) && await activeId(page) === 'overflow-button');

  // A phone sheet stays open when the window widens.
  await page.click('#overflow-button');
  await page.click('#action-keys');
  await sheetReady(page, 'sheet-keys', 'phone Send keys');
  await resize(720);
  await page.locator('#toolbar-keys').waitFor();
  check(await exists(page, '#sheet-keys'), 'widening closed the phone Send keys sheet');
  await page.keyboard.press('Escape');
  await until('phone sheet closed', async () => !(await exists(page, '#sheet-keys')));

  // A tab left selected in a closed drawer never sits beside a phone sheet after widening.
  for (const kind of ['keys', 'reader']) {
    await resize(1024);
    if (kind === 'keys') {
      await page.click('#toolbar-keys');
      await keysTabReady(page, 'Keys in the drawer');
    } else {
      await page.locator('.tools-group').scrollIntoViewIfNeeded();
      await page.click('.tools-group');
      await inspectorReaderReady(page, 'tool call: cargo test', 'Reader in the drawer');
    }
    await outside();
    await resize(700);
    await page.locator('#overflow-button').waitFor();
    if (kind === 'keys') {
      await page.click('#overflow-button');
      await page.click('#action-keys');
      await sheetReady(page, 'sheet-keys', 'phone Send keys after narrowing');
    } else {
      await page.locator('.tools-group').scrollIntoViewIfNeeded();
      await page.click('.tools-group');
      await sheetReady(page, 'sheet-reader', 'phone reader after narrowing');
      await textUntil(page, '#sheet-reader', 'tool call: cargo test', 'phone tools content');
    }
    await resize(1280);
    await inspectorTabSelected(page, 'info', `${kind}: the roomy column opens on Info beside the phone sheet`);
    check(await exists(page, kind === 'keys' ? '#sheet-keys' : '#sheet-reader'), `${kind}: widening closed the phone sheet`);
    check(await page.locator(kind === 'keys' ? '#keys-sequence' : '#reader-more').count() === 1,
      `${kind}: the tab and the sheet are both mounted`);
    await page.keyboard.press('Escape');
    await until(`${kind}: phone sheet closed`, async () => !(await exists(page, '.sheet-layer')));
  }

  // A file preview opened from the drawer's Reader survives narrowing; nothing replaces it.
  await resize(1024);
  await page.locator('.event-read').scrollIntoViewIfNeeded();
  await page.click('.event-read');
  await inspectorReaderReady(page, 'complete message text', 'event Reader in the drawer');
  await page.locator('#inspector-panel-reader').getByRole('link', { name: 'Reader guide' }).click();
  await textUntil(page, '#sheet-file pre', 'Guide contents', 'preview from the drawer Reader');
  await resize(719);
  await page.locator('#overflow-button').waitFor();
  await nextFrame(page);
  check(await exists(page, '#sheet-file') && !(await exists(page, '#sheet-reader')), 'narrowing replaced the open file preview');
  await page.keyboard.press('Escape');
  await until('preview closed', async () => !(await exists(page, '.sheet-layer')));
}

async function workbenchPhoneSheets(open) {
  const { page } = await open({ viewport: { width: 390, height: 844 } });
  await openDetail(page);
  await page.locator('.event-read').scrollIntoViewIfNeeded();
  await page.click('.event-read');
  await sheetReady(page, 'sheet-reader', 'phone event reader sheet');
  await textUntil(page, '#sheet-reader', 'complete message text', 'phone event reader content');
  check(!(await exists(page, '#detail-inspector')), 'the phone detail has an inspector');
  await assertTrap(page, 'sheet-reader', 3);
  await page.keyboard.press('Escape');
  await until('reader closes back to its opener', async () => !(await exists(page, '#sheet-reader'))
    && await page.evaluate(() => document.activeElement?.classList.contains('event-read')));
  await page.click('#overflow-button');
  await page.click('#action-keys');
  await sheetReady(page, 'sheet-keys', 'phone keys sheet');
  check(await page.locator('#sheet-keys .quick-key').count() === 19 && !(await exists(page, '#keys-mode-instant')),
    'the phone keys sheet changed');
  await assertTrap(page, 'sheet-keys', 3);
  await page.keyboard.press('Escape');
  await until('keys sheet closes to More actions', async () => !(await exists(page, '#sheet-keys')) && await activeId(page) === 'overflow-button');
  check(await page.getAttribute('#composer-prompts', 'aria-haspopup') === 'dialog', 'phone ☰ no longer opens a dialog');
  await page.click('#composer-prompts');
  await sheetReady(page, 'sheet-prompts', 'phone prompts sheet');
  check(await activeId(page) === 'prompts-filter', 'the phone prompts sheet did not focus the filter');
  await assertTrap(page, 'sheet-prompts', 3);
  await page.keyboard.press('Escape');
  await until('prompts sheet closes to ☰', async () => !(await exists(page, '#sheet-prompts')) && await activeId(page) === 'composer-prompts');
  await page.click('#tab-term');
  await terminalFits(page);
  check(!(await exists(page, '#term-all-keys')), 'the phone Term offers All 19 keys');
}

// ---------------------------------------------------------------------------------------
// Inspector tasks (1100px and wider): Start, Move, Close and Check launch open in the
// Right Inspector instead of modal sheets.

/**
 * Record every modal sheet or modal dialog that ever attaches, including one that
 * appears and leaves between checks. Call before the first navigation.
 */
async function noModalEver(page) {
  await page.addInitScript(() => {
    window.__yinzModals = [];
    const modal = '.sheet-layer, [role="dialog"][aria-modal="true"]';
    new MutationObserver((records) => {
      for (const record of records) {
        for (const node of record.addedNodes) {
          if (node.nodeType !== 1) continue;
          const found = node.matches(modal) ? node : node.querySelector(modal);
          if (found) window.__yinzModals.push(found.querySelector?.('[role="dialog"]')?.id || found.id || found.className);
        }
      }
    }).observe(document, { childList: true, subtree: true });
  });
}

async function noModalSeen(page, where) {
  const seen = await page.evaluate(() => window.__yinzModals);
  check(Array.isArray(seen) && !seen.length, `${where}: a modal attached: ${JSON.stringify(seen)}`);
}

/** The task region exists, is labelled by its title and holds focus. */
async function taskReady(page, id, title, what) {
  await until(what, () => page.evaluate(([id, title]) => {
    const region = document.getElementById(id);
    const label = region && document.getElementById(region.getAttribute('aria-labelledby'));
    return !!region && region.getAttribute('role') === 'region' && label?.textContent === title
      && region.closest('#detail-inspector') && !document.querySelector('#detail-inspector [role="tablist"]')
      && region.contains(document.activeElement);
  }, [id, title]));
}

/** The tab openers (Reader, Keys, Prompts) present, and whether each is aria-disabled. */
async function tabOpeners(page) {
  return page.evaluate(() => [...document.querySelectorAll('#toolbar-keys, #term-all-keys, #composer-prompts, .tools-group, .event-read')]
    .map((el) => [el.id || el.className, el.getAttribute('aria-disabled') === 'true']));
}

/** Whether focus is on the submit button of a task panel. */
async function focusOnTaskSubmit(page, id) {
  return page.evaluate((id) => {
    const active = document.activeElement;
    return !!active && active.type === 'submit' && !active.disabled && !!active.closest('#' + id);
  }, id);
}

async function fillStart(task, worktree = '/review') {
  await task.getByLabel('Provider').selectOption('codex');
  await task.getByLabel('Project').selectOption('Review');
  await task.getByLabel('Worktree').selectOption(worktree);
}

async function startWorktreeFilter(open, width) {
  const { page, fx } = await open({ viewport: { width, height: 720 } });
  await openList(page);
  await page.click('#start-agent');
  const form = page.locator(launchHost(width));
  await form.getByLabel('Provider').selectOption('codex');
  const paths = ['alpha', 'beta'].map((name) => '/home/developer/projects/yinz/.worktrees/' + name);
  fx.launchTrees.push(...paths.map((path) => ({ path, branch: null })), { path: '/repo/wip', branch: 'feature/one' },
    ...['main', 'docs', 'fix', 'tests'].map((branch) => ({ path: '/repo/' + branch, branch })));
  await form.getByLabel('Project').selectOption('Review');
  const filter = form.getByRole('searchbox');
  const list = form.getByLabel('Worktree');
  const branch = form.getByLabel('Branch name');
  const submit = form.getByRole('button', { name: 'Start agent', exact: true });
  const options = async () => list.evaluate((el) => [...el.options].filter((o) => !o.disabled).map((o) => o.value).join());
  const all = ['new', ...fx.launchTrees.map((t) => t.path)].join();
  await list.waitFor();
  check(await options() === all, 'creation is not first in the worktree list');
  for (const path of paths) {
    await list.selectOption(path);
    check(await list.evaluate((el, path) => {
      const preview = document.getElementById(el.getAttribute('aria-describedby'));
      return preview?.textContent === path && preview.clientWidth > 0 && preview.clientWidth <= el.clientWidth + 2
        && preview.scrollWidth <= preview.clientWidth && preview.scrollHeight <= preview.clientHeight;
    }, path), 'the selected checkout path is missing or clipped');
  }
  await list.evaluate((el) => { el.scrollTop = el.scrollHeight; });
  await filter.fill('repo');
  check(!await list.getAttribute('aria-describedby'), 'filtering kept the previous path preview');
  check(await list.evaluate((el) => el.scrollTop === 0 && el.options[0].value === 'new'), 'creation stayed scrolled out of view');
  await filter.fill('ViEw');
  check(await options() === 'new,/review', 'path filtering lost the detached checkout or creation');
  await list.selectOption('/review');
  check(await submit.isEnabled(), 'a filtered existing worktree cannot be used');
  await filter.fill('FEATURE/one');
  check(await options() === 'new,/repo/wip' && await submit.isDisabled(), 'branch filtering kept a hidden checkout');
  await list.selectOption('new');
  check(await branch.inputValue() === '', 'an existing branch was offered for creation');
  await filter.fill('wip');
  check(await branch.inputValue() === '', 'an existing worktree directory was offered for creation');
  await filter.fill('feature');
  check(await branch.inputValue() === 'feature', 'a partial match blocked a new branch name');
  await filter.press('Enter');
  check(await isFocused(list) && launchPosts(fx) === 0, 'Enter in the filter did not move to the list safely');
  await branch.fill('');
  await list.selectOption('/repo/wip');
  await list.press('Escape');
  await form.waitFor({ state: 'hidden' });
  await page.click('#start-agent');
  await list.waitFor();
  check(await list.inputValue() === '/repo/wip' && await filter.inputValue() === 'feature', 'draft lost its checkout or filter');
  await list.selectOption('new');
  check(await branch.inputValue() === '' && await submit.isDisabled(), 'draft restored an explicitly cleared suggestion');
  await form.getByRole('button', { name: 'Cancel' }).click();
  await page.click('#start-agent');
  await fillStart(form, 'new');
  await filter.fill('feature');
  check(await branch.inputValue() === 'feature', 'Cancel kept a discarded branch edit');
  await filter.fill('');
  check(await options() === all && await branch.inputValue() === '', 'clearing the filter did not reset the list and default');
  await list.selectOption('/review');
  await filter.fill('  Topic/New  ');
  check(await options() === 'new' && await submit.isDisabled(), 'no-match filtering hid creation or selected a checkout');
  await list.selectOption('new');
  check(await branch.inputValue() === 'Topic/New', 'the typed name was not offered for creation');
  await branch.fill('Topic/Edited');
  await filter.fill('other');
  check(await branch.inputValue() === 'Topic/Edited', 'filtering overwrote an edited branch');
  await submit.click();
  await until('the chosen new worktree was submitted', () => fx.count('/api/agent/launch') === 1);
  const { checkout } = fx.bodies('/api/agent/launch')[0];
  check(checkout.type === 'new' && checkout.branch === 'Topic/Edited', 'Start sent the filter instead of the edited branch');
}

async function startSuggestedBranch(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 800 } });
  await openList(page);
  await page.click('#start-agent');
  const form = page.locator('#sheet-start');
  await form.getByLabel('Provider').selectOption('codex');
  await form.getByLabel('Project').selectOption('Review');
  await form.getByRole('searchbox').fill('feature/next');
  await form.getByLabel('Worktree').selectOption('new');
  await form.getByLabel('Worktree').press('Escape');
  await form.waitFor({ state: 'hidden' });
  fx.launchProject = 'Replacement';
  await page.click('#start-agent');
  await form.getByLabel('Project').selectOption(fx.launchProject);
  await form.getByLabel('Worktree').waitFor();
  check(await form.getByLabel('Branch name').inputValue() === 'feature/next', 'replacing a missing project lost the suggested branch');
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await until('the restored draft was submitted', () => launchPosts(fx) === 1);
  const [body] = fx.bodies('/api/agent/launch');
  check(body.project === fx.launchProject && body.checkout.branch === 'feature/next', 'Start sent the wrong project or branch');
}

async function inspectorTasksStart(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await noModalEver(page);
  await useSlowPolling(page);
  const neighbor = row(fx, 'live:dev:8', 'busy');
  fx.rows = [neighbor];
  await openList(page);
  await expectSelection(page, neighbor, 'timeline');
  const startButton = page.locator('#start-agent');
  check(await startButton.getAttribute('aria-haspopup') === null && await startButton.getAttribute('aria-controls') === 'detail-inspector'
    && await startButton.getAttribute('aria-expanded') === 'false', '+ Start agent does not describe the inspector task');
  fx.fail.set('/api/agent/launch-choices', { mode: 'reply', status: 200, times: 1, body: {} });
  await startButton.click();
  await taskReady(page, 'task-start', 'Start agent', 'Start task beside the detail');
  check(await startButton.getAttribute('aria-expanded') === 'true', '+ Start agent does not report the open task');
  check(await exists(page, '#inspector-task-back') && await exists(page, '.detail-page'), 'Start beside a detail lacks ← Info or hid the detail');
  const task = page.locator('#task-start');
  const submit = task.getByRole('button', { name: 'Start agent', exact: true });
  await until('malformed choices reported in the task', async () =>
    (await task.getByRole('alert').allTextContents()).some((text) => text.includes('response this page cannot read')));
  check(await submit.isDisabled(), 'malformed choices enabled Start');
  await task.getByRole('button', { name: 'Retry', exact: true }).click();
  await task.getByLabel('Provider').selectOption('codex');
  await task.getByLabel('Project').selectOption('Review');
  await task.getByLabel('Worktree').selectOption('new');
  check(await submit.isDisabled(), 'a new worktree without a branch enabled Start');
  await task.getByLabel('Branch name').fill('inspector-branch');
  check(await submit.isEnabled(), 'a named new worktree did not enable Start');
  await task.getByLabel('Worktree').selectOption('/review');
  // The list stays usable beside the task.
  await page.locator(cardSelector(neighbor.id)).hover();
  check(await page.locator(cardSelector(neighbor.id)).isVisible(), 'the agent list is hidden beside the Start task');

  fx.fail.set('/api/agent/launch', { mode: 'abort', times: 1 });
  await submit.click();
  await textUntil(page, '#task-start [role=alert]', 'Cannot reach', 'uncertain launch shown in the task');
  const saved = JSON.parse(await savedPendingLaunch(page));
  check(saved?.body?.group === 0, 'the launch did not target the shown group');
  await page.reload();
  await until('the authenticated app after reload', () => exists(page, '#workbench-bar'), NAVIGATION_TIMEOUT);
  await page.click('#start-agent');
  await taskReady(page, 'task-start', 'Start agent', 'Check launch task after reload');
  const checkLaunch = task.getByRole('button', { name: 'Check launch' });
  await checkLaunch.waitFor();

  // Forget launch confirms inline. Cancel and Escape keep the saved launch.
  const forgetLink = task.getByRole('button', { name: 'Forget launch', exact: true });
  const confirmation = page.locator('#task-forget-launch');
  for (const dismiss of ['Cancel', 'Escape']) {
    await forgetLink.click();
    await confirmation.getByText('The original agent may already be running. Starting again could create a second agent.', { exact: true }).waitFor();
    check(await page.getByRole('group', { name: 'Forget launch?' }).count() === 1, 'the inline confirmation is not a labelled group');
    check(await checkLaunch.isDisabled(), 'Check launch stayed enabled during the confirmation');
    check(await confirmation.getByRole('button', { name: 'Cancel' }).evaluate((el) => el === document.activeElement),
      'the confirmation did not take focus');
    if (dismiss === 'Cancel') await confirmation.getByRole('button', { name: 'Cancel' }).click();
    else await page.keyboard.press('Escape');
    await until(`${dismiss} closes only the confirmation`, async () => !await confirmation.count()
      && await exists(page, '#task-start') && await forgetLink.evaluate((el) => el === document.activeElement));
    check(JSON.stringify(JSON.parse(await savedPendingLaunch(page))) === JSON.stringify(saved), `${dismiss} lost the saved launch`);
  }
  await page.evaluate((key) => {
    const remove = Storage.prototype.removeItem;
    Storage.prototype.removeItem = function (item) {
      if (this === sessionStorage && item === key) {
        Storage.prototype.removeItem = remove;
        throw new DOMException('Storage denied', 'SecurityError');
      }
      return remove.call(this, item);
    };
  }, PENDING_LAUNCH);
  await forgetLink.click();
  await page.click('#forget-launch-confirm');
  await textUntil(page, '#task-start [role=alert]', 'Could not remove', 'failed forget keeps recovery');
  check(await checkLaunch.isEnabled() && JSON.parse(await savedPendingLaunch(page)).body.submission_id === saved.body.submission_id,
    'a failed removal lost recovery');
  const choicesBefore = fx.count('/api/agent/launch-choices', 'GET');
  await forgetLink.click();
  await page.click('#forget-launch-confirm');
  await until('forgetting refreshes the choices', async () =>
    fx.count('/api/agent/launch-choices', 'GET') > choicesBefore && await task.getByLabel('Provider').isVisible()
    && await focusInside(page, 'task-start'));
  check(await savedPendingLaunch(page) === null && fx.count('/api/agent/launch') === 1, 'forgetting posted or kept the launch');

  // A lost reply, then Check launch recovers into the launch wait and its verification.
  await fillStart(task);
  fx.fail.set('/api/agent/launch', { mode: 'abort', times: 1 });
  await submit.click();
  await textUntil(page, '#task-start [role=alert]', 'Cannot reach', 'second uncertain launch');
  const fresh = JSON.parse(await savedPendingLaunch(page));
  await checkLaunch.click();
  await textUntil(page, '.banner', 'Waiting for codex', 'recovered launch waits for the conversation');
  check(!await exists(page, '#task-start'), 'the Start task stayed open during the launch wait');
  check(fx.bodies('/api/agent/launch').slice(-2).every((body) => body.submission_id === fresh.body.submission_id),
    'Check launch changed the submission');
  fx.rows = [neighbor, row(fx, AGENT_ID, 'idle')];
  await page.click('#list-refresh');
  await until('verified launch opens the conversation', () => decodeURIComponent(hashOf(page)).startsWith(`#/a/${AGENT_ID}`));
  check(fx.bodies('/api/agent/launch-status').some((body) => body.submission_id === fresh.body.submission_id),
    'the launch opened without verification');
  check(await savedPendingLaunch(page) === null, 'the verified launch kept its receipt');
  await noModalSeen(page, 'Start at 1280px');
}

async function inspectorTasksStartCarry(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await noModalEver(page);
  await useSlowPolling(page);
  const first = row(fx, 'live:dev:8', 'busy');
  const second = row(fx, 'live:dev:10', 'busy');
  const review = row(fx, 'live:dev:9', 'busy', { tab_group: { id: 4, name: 'Review' } });
  fx.rows = [first, second, review];
  await openList(page);
  await page.click('#start-agent');
  await taskReady(page, 'task-start', 'Start agent', 'Start task');
  const task = page.locator('#task-start');
  await task.getByLabel('Provider').selectOption('codex');
  await task.getByLabel('Project').selectOption('Review');
  await task.getByLabel('Worktree').selectOption('new');
  await task.getByLabel('Branch name').fill('carried');
  const values = async () => [await task.getByLabel('Provider').inputValue(), await task.getByLabel('Branch name').inputValue()].join('|');
  await page.locator(cardSelector(second.id) + ' .agent-open-area').click();
  await expectSelection(page, second, 'timeline');
  check(await values() === 'codex|carried', 'opening a card ended or reset the Start task');
  const reviewLink = panelLinkFor(page, groupRoute('browser-check', 4));
  await reviewLink.click();
  await expectSelection(page, review, 'timeline');
  check(await values() === 'codex|carried', 'a Tab Groups link ended or reset the Start task');
  await page.click('#tab-term');
  await until('the preview Term tab pushed its detail entry', () => decodeURIComponent(hashOf(page)).includes('tab=term'));
  check(await values() === 'codex|carried', 'the preview tab push ended or reset the Start task');
  await task.getByLabel('Worktree').selectOption('/review');
  await holdResponse(page, '/api/agent/launch');
  await task.getByRole('button', { name: 'Start agent', exact: true }).click();
  await waitForHeldResponse(page);
  const [body] = fx.bodies('/api/agent/launch');
  check(body.group === 4, `the launch targeted group ${body.group}, not the shown group 4`);
  await page.goBack();
  await expectSelection(page, review, 'timeline');
  check(await exists(page, '#task-start'), 'Back ended the Start task while its launch was in flight');
  await releaseResponse(page);
  await textUntil(page, '.banner', 'Waiting for codex', 'the reply starts the wait in the current entry');
  fx.rows = [first, second, review, row(fx, AGENT_ID, 'idle')];
  await page.click('#list-refresh');
  await until('the verified child opens', () => decodeURIComponent(hashOf(page)).startsWith(`#/a/${AGENT_ID}`));
  check(fx.bodies('/api/agent/launch-status').some((b) => b.submission_id === body.submission_id), 'the child opened without verification');
  await noModalSeen(page, 'carried Start');
}

async function inspectorTasksStartFence(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await useSlowPolling(page);
  fx.rows = [row(fx, 'live:dev:8', 'busy'), row(fx, 'live:dev:9', 'busy', { tab_group: { id: 4, name: 'Review' } })];
  await openList(page);
  await switchGroup(page, 'browser-check', 4);
  await page.click('#start-agent');
  const task = page.locator('#task-start');
  await fillStart(task);
  await holdResponse(page, '/api/agent/launch');
  await task.getByRole('button', { name: 'Start agent', exact: true }).click();
  await waitForHeldResponse(page);
  await page.setViewportSize({ width: 390, height: 800 });
  await page.locator('#sheet-start').waitFor();
  await page.evaluate(() => history.back());
  await until('Back closes the phone Start sheet', async () => !await exists(page, '#sheet-start')
    && hashOf(page) === groupRoute('browser-check', 0));
  const reads = fx.count('/api/agents');
  await releaseResponse(page);
  await nextFrame(page);
  check(fx.count('/api/agents') === reads && !await exists(page, '#main .banner'), 'an ended Start task applied its late reply');
  const [submitted] = fx.bodies('/api/agent/launch');
  check(await savedPendingLaunch(page) === JSON.stringify({ operation: 'launch', body: submitted }), 'the late reply lost the saved launch');
  await page.click('#start-agent');
  await page.locator('#sheet-start').getByRole('button', { name: 'Check launch' }).click();
  await until('Check launch reuses the saved body', () => fx.bodies('/api/agent/launch').length === 2);
  check(JSON.stringify(fx.bodies('/api/agent/launch')[1]) === JSON.stringify(submitted), 'Check launch changed the submission');
}

async function inspectorTasksStartAgentless(open) {
  const { page, fx } = await open({ viewport: { width: 1100, height: 720 } });
  await noModalEver(page);
  fx.rows = [];
  await openApp(page, '#/');
  await textUntil(page, '#list-empty', 'No agents', 'empty list');
  check(!await exists(page, '#detail-inspector'), 'the 1100px workbench opened an inspector with no agent');
  await page.focus('#start-agent');
  await page.keyboard.press('Enter');
  await taskReady(page, 'task-start', 'Start agent', 'agent-less Start task');
  check(!await exists(page, '#inspector-task-back') && !await exists(page, '.detail-page'), 'agent-less Start offered ← Info or a detail');
  check(await page.evaluate(() => document.querySelector('.desktop-workbench').classList.contains('inspector-open')
    && document.getElementById('detail-inspector').getBoundingClientRect().width >= 280), 'the agent-less column is not open');
  await page.keyboard.press('Escape');
  await until('Escape cancels and focuses + Start agent', async () => !await exists(page, '#detail-inspector') && await activeId(page) === 'start-agent');
  await page.keyboard.press('Enter');
  const task = page.locator('#task-start');
  await task.getByLabel('Provider').selectOption('codex');
  await page.click('#list-refresh');
  await page.click('#start-agent');
  await until('+ Start agent again focuses the open task', () => focusInside(page, 'task-start'));
  check(await task.getByLabel('Provider').inputValue() === 'codex', 'reopening Start reset its fields');
  await task.getByRole('button', { name: 'Cancel' }).click();
  await until('Cancel focuses + Start agent', async () => !await exists(page, '#task-start') && await activeId(page) === 'start-agent');
  await noModalSeen(page, 'agent-less Start');
}

async function inspectorTasksMove(open) {
  for (const part of ['errors', 'promote']) {
    const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
    await noModalEver(page);
    await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
    const agent = row(fx, AGENT_ID, 'busy');
    const neighbor = row(fx, 'live:dev:8', 'busy');
    fx.rows = [agent, neighbor, row(fx, 'live:dev:9', 'busy', { tab_group: { id: 4, name: 'Review' } })];
    await openList(page);
    await expectSelection(page, agent, 'timeline');
    const source = hashOf(page);
    const move = page.locator('#task-move');
    const submit = move.getByRole('button', { name: 'Move agent', exact: true });
    const group = move.getByLabel('Group', { exact: true });
    const tab = move.getByLabel('Tab', { exact: true });
    const openMove = async () => {
      await page.click('#toolbar-move');
      await taskReady(page, 'task-move', 'Move agent', 'Move task');
      await group.waitFor();
    };
    await openMove();
    check(await page.getAttribute('#toolbar-move', 'aria-haspopup') === null && await page.getAttribute('#toolbar-move', 'aria-expanded') === 'true'
      && await page.getAttribute('#toolbar-move', 'aria-controls') === 'detail-inspector', 'Move does not describe the inspector task');
    await textUntil(page, '#task-move', 'Current location · browser-check', 'current location shown');
    if (part === 'errors') {
      await group.selectOption('0');
      const currentTab = await move.locator('option[value="old"]').evaluate((el) => [el.disabled, el.outerHTML, el.parentElement.outerHTML]);
      check(currentTab[0], `the current tab is selectable: ${JSON.stringify(currentTab)}`);
      const inventories = fx.count('/api/agent/destinations');
      await move.getByRole('button', { name: 'Refresh destinations' }).click();
      await until('Refresh destinations reloads', () => fx.count('/api/agent/destinations') > inventories);
      await group.selectOption('4');
      await tab.selectOption('other');
      fx.fail.set('/api/agent/move', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'unavailable', message: 'Destination unavailable' } } });
      // Enter disables the focused submit button; the failed reply returns focus to it.
      await submit.focus();
      await page.keyboard.press('Enter');
      await textUntil(page, '#task-move [role="alert"]', 'Destination unavailable', 'Move error inline');
      await until('focus returns to Move agent after the error', () => focusOnTaskSubmit(page, 'task-move'));
      // The preview's own tab push keeps the task and its choices.
      await page.click('#tab-term');
      await until('Term promoted the preview', () => decodeURIComponent(hashOf(page)).includes('tab=term'));
      check(await exists(page, '#task-move') && await group.inputValue() === '4' && await tab.inputValue() === 'other',
        'the preview tab push ended the Move task or its choices');
      await submit.click();
      await textUntil(page, '#toast', 'Agent moved.', 'Move success toast');
      await inspectorTabSelected(page, 'info', 'Move returns to Info');
      check(await activeId(page) === 'toolbar-move', 'Move success did not return focus to the toolbar');
      const [moved] = fx.bodies('/api/agent/move');
      check(JSON.stringify(fx.bodies('/api/agent/move').at(-1).destination) === JSON.stringify({ type: 'tab', group: 4, tab: 5, incarnation: 'other' })
        && moved.destination.incarnation === 'other', 'Move did not pin the tab incarnation');
      await page.goBack();
      await until('Back returns to the source group', () => hashOf(page) === source);
    } else {
      for (const [choice, destination] of [['new tab', { type: 'new_tab', group: 4, name: 'Docs' }],
        ['new group', { type: 'new_group', name: 'Ops', tab_name: '' }]]) {
        if (choice === 'new tab') {
          await group.selectOption('4');
          await tab.selectOption('new');
          await move.getByLabel('Tab name (optional)').fill('Docs');
        } else {
          await group.selectOption('new');
          await move.getByLabel('Group name (optional)').fill('Ops');
          check(await move.getByLabel('Tab name (optional)').inputValue() === '', 'the optional tab name was prefilled');
        }
        fx.fail.set('/api/agent/move', { mode: 'reply', times: 1, status: 200, body: { ok: true } });
        await submit.click();
        await textUntil(page, '#toast', 'Agent moved.', `${choice} success`);
        await until(`${choice} closes the task`, async () => !await exists(page, '#task-move'));
        check(JSON.stringify(fx.bodies('/api/agent/move').at(-1).destination) === JSON.stringify(destination), `${choice} body`);
        if (choice === 'new tab') {
          check(hashOf(page) === detailHash(), 'Move did not promote the implicit preview');
          await openMove();
        }
      }
      await page.goBack();
      await until('Back after promotion returns to the source group', () => hashOf(page) === source);
    }
    await noModalSeen(page, `Move ${part}`);
  }
}

async function inspectorTasksClose(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await noModalEver(page);
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  fx.live = { title: 'Desk agent', location: { group: { id: 4, name: 'Review' }, tab: { id: 5, name: 'Shell' } } };
  const agent = row(fx, AGENT_ID, 'busy', { tab_group: { id: 4, name: 'Review' } });
  const other = row(fx, 'live:dev:8', 'busy');
  fx.rows = [agent, other];
  await openList(page);
  await switchGroup(page, 'browser-check', 4);
  await expectSelection(page, agent, 'timeline');
  await page.click('#toolbar-close');
  await taskReady(page, 'task-close-agent', 'Close agent?', 'Close task');
  await textUntil(page, '#task-close-agent',
    'Close Desk agent in browser-check · Review (#4) · Shell (#5) · 7? Its archived conversation will remain available.', 'close message');
  await page.locator('#task-close-agent').getByRole('button', { name: 'Cancel' }).click();
  await inspectorTabSelected(page, 'info', 'Cancel returns to Info');
  check(await activeId(page) === 'toolbar-close' && fx.count('/api/agent/close') === 0, 'Cancel closed the agent or lost focus');
  await page.click('#toolbar-close');
  await page.click('#inspector-task-back');
  await inspectorTabSelected(page, 'info', '← Info returns to Info');
  await page.click('#toolbar-close');
  await taskReady(page, 'task-close-agent', 'Close agent?', 'Close task again');
  await page.locator('#task-close-agent').getByRole('button', { name: 'Close agent', exact: true }).click();
  await expectSelection(page, other, 'timeline');
  check(hashOf(page) === groupRoute('browser-check', 0) && fx.count('/api/agent/close') === 1, 'Close did not return to the remaining group');
  await noModalSeen(page, 'Close at 1280px');
}

async function inspectorTasksExit(open) {
  // AC6: another agent, a retarget in place and lost management end a task.
  for (const change of ['switch', 'retarget', 'manage']) {
    const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
    await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
    const other = row(fx, 'live:dev:8', 'busy');
    fx.rows = [row(fx, AGENT_ID, 'busy'), other];
    await openList(page);
    await page.click(change === 'manage' ? '#toolbar-move' : '#toolbar-close');
    const id = change === 'manage' ? 'task-move' : 'task-close-agent';
    await page.locator('#' + id).waitFor();
    if (change === 'switch') {
      await page.locator(cardSelector(other.id) + ' .agent-open-area').click();
      await expectSelection(page, other, 'timeline');
    } else {
      fx[change === 'retarget' ? 'retarget' : 'live'] = change === 'retarget' ? true : { current_session: false };
      await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    }
    await inspectorTabSelected(page, 'info', `${change} returns the task to Info`);
    check(!await exists(page, '#' + id), `${change} kept the task`);
  }

  // Busy tasks: nothing dismisses them, and the other owner's openers wait.
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  const other = row(fx, 'live:dev:8', 'busy');
  fx.rows = [row(fx, AGENT_ID, 'busy'), other];
  await openList(page);
  await page.click('#toolbar-move');
  const move = page.locator('#task-move');
  await move.getByLabel('Group', { exact: true }).selectOption('4');
  await move.getByLabel('Tab', { exact: true }).selectOption('other');
  fx.fail.set('/api/agent/move', { mode: 'hold', times: 1 });
  await move.getByRole('button', { name: 'Move agent', exact: true }).click();
  await until('Move in flight', () => fx.held.length === 1);
  check(await page.locator('#inspector-task-back').isDisabled() && await move.getByRole('button', { name: 'Cancel' }).isDisabled(),
    'a busy Move can be dismissed');
  check(await page.locator('#start-agent').isDisabled() && await page.getAttribute('#inspector-toggle', 'aria-disabled') === 'true'
    && await page.getAttribute('#toolbar-close', 'aria-disabled') === 'true', 'openers stayed enabled during a Move');
  const busyOpeners = await tabOpeners(page);
  check(busyOpeners.some(([id]) => id === 'toolbar-keys') && busyOpeners.every(([, disabled]) => disabled),
    `tab openers stayed enabled during a Move: ${JSON.stringify(busyOpeners)}`);
  // The disabled form drops focus; the task region keeps it, so Escape reaches the inspector.
  check(await focusInside(page, 'task-move'), 'focus left the busy Move task');
  await page.keyboard.press('Escape');
  // aria-disabled controls stay focusable and clickable; they must do nothing.
  await page.click('#inspector-toggle', { force: true });
  await page.click('#toolbar-close', { force: true });
  await page.click('#toolbar-keys', { force: true });
  await nextFrame(page);
  check(await exists(page, '#task-move') && !await exists(page, '#task-close-agent'), 'a busy Move was replaced or dismissed');
  // The reply lands after a switch: it never acts on the newly shown agent.
  await page.locator(cardSelector(other.id) + ' .agent-open-area').click();
  await expectSelection(page, other, 'timeline');
  const opened = hashOf(page);
  await fx.held.shift().fulfill({ status: 200, json: { ok: true } });
  await textUntil(page, '#toast', 'Agent moved.', 'late Move reply');
  check(hashOf(page) === opened && !await exists(page, '#task-move, #task-close-agent'), 'a late Move reply acted on another agent');

  // A held Start makes the detail's task openers wait.
  await page.click('#start-agent');
  const task = page.locator('#task-start');
  await fillStart(task);
  fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
  await task.getByRole('button', { name: 'Start agent', exact: true }).focus();
  await page.keyboard.press('Enter');
  await until('Start in flight', () => fx.held.length === 1);
  check(await page.getAttribute('#toolbar-move', 'aria-disabled') === 'true' && await page.getAttribute('#toolbar-close', 'aria-disabled') === 'true',
    'Move and Close stayed enabled during a Start');
  const startOpeners = await tabOpeners(page);
  check(startOpeners.some(([id]) => id === 'toolbar-keys') && startOpeners.every(([, disabled]) => disabled),
    `tab openers stayed enabled during a Start: ${JSON.stringify(startOpeners)}`);
  await page.click('#toolbar-move', { force: true });
  await page.click('#toolbar-keys', { force: true });
  await page.locator('#task-start').focus();
  await page.keyboard.press('Escape');
  await nextFrame(page);
  check(await exists(page, '#task-start') && !await exists(page, '#task-move') && !await exists(page, '#inspector-panel-keys'),
    'a busy Start was replaced or dismissed');
  fx.releaseHeld();
  await textUntil(page, '#task-start [role=alert]', 'Cannot reach', 'held Start fails in place');
  await until('focus returns to Start agent after the error', () => focusOnTaskSubmit(page, 'task-start'));
  const settledOpeners = await tabOpeners(page);
  check(settledOpeners.every(([, disabled]) => !disabled), `tab openers stayed unavailable after Start settled: ${JSON.stringify(settledOpeners)}`);
  // Escape from the restored focus cancels the failed Start.
  await page.keyboard.press('Escape');
  await inspectorTabSelected(page, 'info', 'Escape after a failed Start returns to Info');
  check(!await exists(page, '#task-start') && await activeId(page) === 'start-agent', 'Escape after a failed Start did not end it');
}

async function inspectorTasksTabs(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  fx.rows = [row(fx, AGENT_ID, 'busy')];
  await openList(page);
  await expectInspector(page, true);
  // Go to inspector reaches an open task.
  await page.click('#toolbar-move');
  await page.locator('#task-move').waitFor();
  await page.focus('#inspector-skip');
  await page.keyboard.press('Enter');
  check(await focusInside(page, 'detail-inspector'), 'Go to inspector missed the task');
  // A tab opener replaces an idle task and shows its own tab.
  await page.click('#toolbar-keys');
  await keysTabReady(page, 'Send keys replaces the idle Move');
  check(!await exists(page, '#task-move') && await page.getAttribute('#toolbar-keys', 'aria-expanded') === 'true', 'Keys did not replace the task');
  // ...and an idle Start beside the detail.
  await page.click('#start-agent');
  await taskReady(page, 'task-start', 'Start agent', 'Start replaces Keys');
  check(await page.getAttribute('#toolbar-keys', 'aria-expanded') === 'false', 'Keys reports itself shown under Start');
  await page.click('#toolbar-keys');
  await keysTabReady(page, 'Send keys replaces the idle Start');
  check(!await exists(page, '#task-start'), 'Keys left the Start task open');
  // Start opened over Keys: ← Info, Cancel and Escape return to Info, not Keys.
  for (const leave of ['back', 'cancel', 'escape']) {
    await page.click('#toolbar-keys');
    await keysTabReady(page, `Keys before Start (${leave})`);
    await page.click('#start-agent');
    await taskReady(page, 'task-start', 'Start agent', `Start over Keys (${leave})`);
    if (leave === 'back') await page.click('#inspector-task-back');
    else if (leave === 'cancel') await page.locator('#task-start').getByRole('button', { name: 'Cancel' }).click();
    else await page.keyboard.press('Escape');
    await inspectorTabSelected(page, 'info', `Start over Keys: ${leave} shows Info`);
  }
  // Opening Start ends an idle Move; hiding the column ends a task.
  await page.click('#toolbar-move');
  await page.locator('#task-move').waitFor();
  await page.click('#start-agent');
  await taskReady(page, 'task-start', 'Start agent', 'Start claims the column from Move');
  await page.click('#inspector-task-back');
  await inspectorTabSelected(page, 'info', 'Start ← Info shows Info');
  check(await activeId(page) === 'start-agent', '← Info did not return focus to + Start agent');
  await page.click('#toolbar-close');
  await page.locator('#task-close-agent').waitFor();
  await page.click('#inspector-toggle');
  await expectInspector(page, false, 'hiding the column ends the task');
  await page.click('#inspector-toggle');
  await expectInspector(page, true, 'the column shows Info again');
}

async function inspectorTasksRecovery(open) {
  for (const operation of ['dupe', 'fork']) {
    const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
    await noModalEver(page);
    await openDetail(page);
    await page.locator('.action-toolbar').waitFor();
    fx.fail.set('/api/agent/' + operation, { mode: 'abort', times: 1 });
    if (operation === 'dupe') await page.click('#toolbar-dupe');
    else {
      await page.click('#toolbar-fork');
      await page.locator('#toolbar-fork-strip [data-provider="cursor"]').click();
    }
    await page.locator('#toolbar-check-launch').waitFor();
    check(await page.getAttribute('#toolbar-check-launch', 'aria-haspopup') === null
      && await page.getAttribute('#toolbar-check-launch', 'aria-controls') === 'detail-inspector', 'Check launch does not describe the task');
    await page.click('#toolbar-check-launch');
    await taskReady(page, 'task-start', 'Start agent', `${operation} recovery task`);
    const task = page.locator('#task-start');
    await textUntil(page, '#task-start', operation === 'fork' ? 'Fork agent · cursor' : 'Dupe agent · codex', 'recovery summary');
    await task.getByRole('button', { name: 'Forget launch', exact: true }).click();
    await page.locator('#task-forget-launch').getByRole('button', { name: 'Cancel' }).click();
    await page.keyboard.press('Escape');
    const button = operation === 'fork' ? 'toolbar-fork' : 'toolbar-dupe';
    await until('Escape returns to Info and the toolbar', async () => !await exists(page, '#task-start') && await activeId(page) === button);
    await page.click('#' + button);
    await taskReady(page, 'task-start', 'Start agent', `${operation} with a saved launch opens recovery`);
    if (operation === 'dupe') {
      await task.getByRole('button', { name: 'Check launch' }).click();
      await textUntil(page, '.banners', 'Waiting for codex', 'recovered Dupe waits');
      check(!await exists(page, '#task-start'), 'recovery stayed open after its launch');
    } else {
      await task.getByRole('button', { name: 'Forget launch', exact: true }).click();
      await page.click('#forget-launch-confirm');
      await until('Forget launch ends the recovery task', async () => !await exists(page, '#task-start') && await activeId(page) === button);
      check(await savedPendingLaunch(page) === null, 'Forget launch kept the saved launch');
    }
    check(fx.count('/api/agent/' + operation) === (operation === 'dupe' ? 2 : 1), 'recovery posted an unexpected launch');
    await noModalSeen(page, `${operation} recovery`);
  }
}

async function inspectorTasksResize(open) {
  const { page } = await open({ viewport: { width: 1100, height: 720 } });
  await openList(page);
  await page.click('#start-agent');
  const task = page.locator('#task-start, #sheet-start');
  await task.getByLabel('Provider').selectOption('codex');
  await task.getByLabel('Project').selectOption('Review');
  await task.getByLabel('Worktree').selectOption('new');
  const branch = task.getByLabel('Branch name');
  await branch.fill('across-tiers');
  await branch.focus();
  for (const [width, host] of [[1099, 'sheet-start'], [1100, 'task-start'], [1280, 'task-start'], [719, 'sheet-start'], [1280, 'task-start']]) {
    await page.setViewportSize({ width, height: 720 });
    await page.locator('#' + host).waitFor();
    await until(`Branch name keeps its value and focus at ${width}px`, async () =>
      await branch.inputValue() === 'across-tiers' && await branch.evaluate((el) => el === document.activeElement));
    check(await task.getByLabel('Provider').inputValue() === 'codex', `the provider reset at ${width}px`);
  }
  // A Move sheet opened at 1024px continues as a visible task at 1100px.
  await page.keyboard.press('Escape');
  await page.setViewportSize({ width: 1024, height: 720 });
  await page.locator('.action-toolbar').waitFor();
  await page.click('#toolbar-move');
  await sheetReady(page, 'sheet-move', 'Move sheet at 1024px');
  await page.setViewportSize({ width: 1100, height: 720 });
  await taskReady(page, 'task-move', 'Move agent', 'the Move sheet becomes a visible task at 1100px');
  check(await page.evaluate(() => document.getElementById('detail-inspector').getBoundingClientRect().width >= 280), 'the Move task column is hidden');
  await page.setViewportSize({ width: 1279, height: 720 });
  await page.setViewportSize({ width: 1280, height: 720 });
  await page.locator('#task-move').waitFor();
  check(await page.evaluate(() => document.getElementById('detail-inspector').getBoundingClientRect().width >= 280), 'a band change hid the Move task');
}

// A DetailView stays mounted across 720px, so its busy report must reach AgentPages
// at every tier: a Move that settles on the other side releases the other openers.
async function inspectorTasksBusyAcrossPhone(open) {
  const selectMove = async (move) => {
    await move.getByLabel('Group', { exact: true }).selectOption('4');
    await move.getByLabel('Tab', { exact: true }).selectOption('other');
  };
  {
    // Held at the split tier, settled on a phone.
    const { page, fx } = await open({ viewport: { width: 844, height: 390 } });
    await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
    fx.rows = [row(fx, AGENT_ID, 'busy')];
    await openDetail(page);
    await page.locator('.action-toolbar').waitFor();
    await page.click('#toolbar-move');
    const move = page.locator('#sheet-move');
    await selectMove(move);
    fx.fail.set('/api/agent/move', { mode: 'hold', times: 1 });
    await move.getByRole('button', { name: 'Move agent', exact: true }).click();
    await until('split Move in flight', () => fx.held.length === 1);
    check(!await exists(page, '#start-agent'), '+ Start agent stayed available during a split Move');
    await page.setViewportSize({ width: 390, height: 844 });
    await page.locator('#detail-back').waitFor();
    await fx.held.shift().fulfill({ status: 200, json: { ok: true } });
    await textUntil(page, '#toast', 'Agent moved.', 'the Move settles on a phone');
    await until('the Move sheet closes on a phone', async () => !await exists(page, '#sheet-move'));
    // The same DetailView at 1280px: nothing is in flight, so nothing waits.
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.locator('.action-toolbar').waitFor();
    await until('the desktop openers are idle after the phone reply', async () =>
      await page.getAttribute('#inspector-toggle', 'aria-disabled') !== 'true' && !await page.locator('#start-agent').isDisabled()
        && await page.getAttribute('#toolbar-close', 'aria-disabled') !== 'true');
    await page.click('#toolbar-close');
    await page.locator('#task-close-agent').waitFor();
    await page.locator('#task-close-agent').focus();
    await page.keyboard.press('Escape');
    await until('Close returns to Info', async () => !await exists(page, '#task-close-agent'));
    // Back on a phone, the list offers + Start agent again.
    await page.setViewportSize({ width: 390, height: 844 });
    await page.click('#detail-back');
    await page.locator('#list-header #start-agent').waitFor();
    await page.click('#list-header #start-agent');
    await sheetReady(page, 'sheet-start', 'phone Start after a Move settled across 720px');
  }
  {
    // Held on a phone, still in flight at 1280px.
    const { page, fx } = await open({ viewport: { width: 390, height: 844 } });
    await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
    fx.rows = [row(fx, AGENT_ID, 'busy')];
    await openDetail(page);
    await page.click('#overflow-button');
    await page.click('#action-move');
    const move = page.locator('#sheet-move');
    await selectMove(move);
    fx.fail.set('/api/agent/move', { mode: 'hold', times: 1 });
    await move.getByRole('button', { name: 'Move agent', exact: true }).click();
    await until('phone Move in flight', () => fx.held.length === 1);
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.locator('#task-move').waitFor();
    await until('a phone Move keeps the desktop openers waiting', async () =>
      await page.locator('#start-agent').isDisabled() && await page.getAttribute('#inspector-toggle', 'aria-disabled') === 'true'
        && await page.getAttribute('#toolbar-close', 'aria-disabled') === 'true');
    await page.click('#start-agent', { force: true });
    await nextFrame(page);
    check(await exists(page, '#task-move') && !await exists(page, '#task-start'), 'Start replaced a Move held since the phone');
    await fx.held.shift().fulfill({ status: 200, json: { ok: true } });
    await textUntil(page, '#toast', 'Agent moved.', 'the phone Move settles at 1280px');
    await until('the desktop openers are idle after the reply', async () =>
      !await page.locator('#start-agent').isDisabled() && await page.getAttribute('#inspector-toggle', 'aria-disabled') !== 'true');
  }
}

// With a saved launch, Dupe and Fork open Check-launch recovery; a busy task disables
// them like Move and Close instead of leaving them silently inert.
async function inspectorTasksBusyRecovery(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await noModalEver(page);
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  fx.rows = [row(fx, AGENT_ID, 'busy')];
  await openList(page);
  await page.locator('.action-toolbar').waitFor();
  const disabled = async (id) => await page.getAttribute('#' + id, 'aria-disabled') === 'true';
  check(!await disabled('toolbar-dupe') && !await disabled('toolbar-fork'), 'Dupe or Fork disabled while idle');
  await page.click('#start-agent');
  const task = page.locator('#task-start');
  await fillStart(task);
  fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
  await task.getByRole('button', { name: 'Start agent', exact: true }).click();
  await until('Start in flight', () => fx.held.length === 1);
  check(await savedPendingLaunch(page) !== null, 'Start did not save its launch before the request');
  await until('Dupe and Fork wait for the Start', async () => await disabled('toolbar-dupe') && await disabled('toolbar-fork')
    && await disabled('toolbar-move') && await disabled('toolbar-close'));
  // aria-disabled controls stay clickable; they must do nothing.
  await page.click('#toolbar-dupe', { force: true });
  await page.click('#toolbar-fork', { force: true });
  await nextFrame(page);
  check(await exists(page, '#task-start') && !await exists(page, '#toolbar-fork-strip')
    && fx.count('/api/agent/dupe') === 0 && fx.count('/api/agent/fork') === 0, 'a busy Start let Dupe or Fork act');
  fx.releaseHeld();
  await textUntil(page, '#task-start [role=alert]', 'Cannot reach', 'held Start fails in place');
  await until('Dupe and Fork are enabled once the Start settles', async () => !await disabled('toolbar-dupe') && !await disabled('toolbar-fork'));
  check(await savedPendingLaunch(page) !== null, 'the unknown Start outcome lost its saved launch');
  await page.click('#toolbar-dupe');
  await taskReady(page, 'task-start', 'Start agent', 'Dupe with the saved launch opens recovery');
  check(fx.count('/api/agent/dupe') === 0, 'Dupe with a saved launch posted a new launch');
  await noModalSeen(page, 'busy recovery openers');
}

// ---------------------------------------------------------------------------------------
// Launch rejections: the host says that no agent was started, so the saved launch
// is dropped and the form can be corrected. Nothing is sent again without a press.

const LAUNCH_REJECTED = 'No agent was started: preparing the checkout failed. Check the branch and worktree, then start again.';
// A first reply also carries Git's reason, whose line break the page shows as a space.
const GIT_REJECTED = "No agent was started: git could not create the worktree: Preparing worktree (new branch 'main/topic')\nfatal: cannot lock ref 'refs/heads/main/topic': 'refs/heads/main' exists; cannot create 'refs/heads/main/topic'";
const LAUNCH_POSTS = ['/api/agent/launch', '/api/agent/dupe', '/api/agent/fork'];
const launchPosts = (fx) => LAUNCH_POSTS.reduce((total, path) => total + fx.count(path, 'POST'), 0);
const launchReplyOnce = (status, code, message) => ({ mode: 'reply', times: 1, status, body: { error: { code, message } } });
const rejectedOnce = () => launchReplyOnce(409, 'launch_rejected', LAUNCH_REJECTED);
const launchHost = (width) => width >= 1100 ? '#task-start' : '#sheet-start';

/**
 * Wait until the choices requested after a rejection have arrived and the form is
 * idle, which is when a replayed automatic submit would fire, then check that no
 * launch, dupe or fork was sent.
 */
async function nothingMoreSent(page, fx, container, choicesBefore, posts, where) {
  await until(`${where}: refreshed choices`, () => fx.count('/api/agent/launch-choices', 'GET') > choicesBefore);
  await formIdle(page, container, where);
  check(launchPosts(fx) === posts, `${where}: sent ${launchPosts(fx) - posts} launches without a press`);
}

async function formIdle(page, container, where) {
  await until(`${where}: idle form`, () => page.evaluate((selector) => {
    const form = document.querySelector(selector + ' form');
    return !!form && !form.querySelector('fieldset').disabled && !form.textContent.includes('Loading choices');
  }, container));
  await idle(page);
  // Passive effects run after a paint; give two of them the chance to submit.
  await nextFrame(page);
  await page.evaluate(() => new Promise((resolve) => setTimeout(resolve)));
  await nextFrame(page);
  await idle(page);
}

async function startFields(form) {
  return {
    provider: await form.getByLabel('Provider').inputValue(), project: await form.getByLabel('Project').inputValue(),
    worktree: await form.getByLabel('Worktree').inputValue(), branch: await form.getByLabel('Branch name').inputValue(),
  };
}

/** An agent in another pane than the fixture's launches, so a launch keeps waiting. */
function agentElsewhere(fx) {
  fx.rows = [row(fx, AGENT_ID, 'idle', { pane_id: 'terminal_1' })];
}

const ATTEMPTED = { provider: 'codex', project: 'Review', worktree: 'new', branch: 'taken-branch' };

async function attemptedFields(form, where) {
  await form.getByLabel('Worktree').waitFor();
  const fields = await startFields(form);
  check(JSON.stringify(fields) === JSON.stringify(ATTEMPTED), `${where}: fields were ${JSON.stringify(fields)}`);
}

async function fillNewBranch(form) {
  await fillStart(form, 'new');
  await form.getByLabel('Branch name').fill(ATTEMPTED.branch);
}

/** Correct the branch and press once: one POST, a new ID, and the launch wait. */
async function correctedLaunch(page, fx, form, rejectedIds, where) {
  const posts = launchPosts(fx);
  const branch = form.getByLabel('Branch name');
  if (await branch.inputValue() !== 'free-branch') await branch.fill('free-branch');
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await textUntil(page, '.banner', 'Waiting for codex', `${where}: corrected launch`);
  const body = fx.bodies('/api/agent/launch').at(-1);
  check(launchPosts(fx) === posts + 1, `${where}: the corrected launch sent ${launchPosts(fx) - posts} POSTs`);
  check(!rejectedIds.includes(body.submission_id), `${where}: the corrected launch reused a rejected ID`);
  check(JSON.stringify(body.checkout) === JSON.stringify({ type: 'new', branch: 'free-branch' })
    && body.kind === 'codex' && body.project === fx.launchProject, `${where}: corrected body ${JSON.stringify(body)}`);
  return body;
}

async function rejectedStart(open, width, height) {
  const { page, fx } = await open({ viewport: { width, height } });
  const container = launchHost(width);
  if (width >= 1100) await noModalEver(page);
  agentElsewhere(fx);
  await useSlowPolling(page);
  await openList(page);
  await page.click('#start-agent');
  const form = page.locator(container);
  const start = form.getByRole('button', { name: 'Start agent', exact: true });
  fx.launchTrees.push({ path: '/repo/main', branch: 'main' }, { path: '/repo/fix', branch: 'fix' });
  await form.getByLabel('Provider').selectOption('codex');
  await form.getByLabel('Project').selectOption('Review');
  await form.getByRole('searchbox').fill(ATTEMPTED.branch);
  await form.getByLabel('Worktree').selectOption('new');

  // First POSTs: the checkout failed, then the body itself was refused.
  const ids = [];
  for (const [reply, text] of [[launchReplyOnce(409, 'launch_rejected', GIT_REJECTED), GIT_REJECTED.replace('\n', ' ')], [launchReplyOnce(400, 'invalid', 'Invalid branch name'), 'Invalid branch name']]) {
    fx.fail.set('/api/agent/launch', reply);
    const choices = fx.count('/api/agent/launch-choices', 'GET');
    await start.click();
    await textUntil(page, `${container} [role=alert]`, text, `rejected Start: ${text}`);
    ids.push(fx.bodies('/api/agent/launch').at(-1).submission_id);
    check(await savedPendingLaunch(page) === null, `${text}: the rejected launch stayed saved`);
    await nothingMoreSent(page, fx, container, choices, ids.length, text);
    await attemptedFields(form, text);
    check(await isFocused(form.getByLabel('Branch name')), `${text}: focus did not return to the branch`);
    if (width < 1100) check(await form.locator('.sheet-body').evaluate((sheet) => {
      const bounds = sheet.getBoundingClientRect();
      return ['[name=branch]', '[role=alert]'].every((selector) => {
        const rect = sheet.querySelector(selector).getBoundingClientRect();
        return rect.top >= bounds.top - 1 && rect.bottom <= bounds.bottom + 1;
      });
    }), 'the refreshed worktree list pushed the branch or rejection out of view');
    check(await form.getByRole('button', { name: 'Check launch' }).count() === 0 && await start.isEnabled(), `${text}: the form stayed locked`);
  }
  check(new Set(ids).size === ids.length, 'a retry reused the rejected submission ID');
  const list = form.getByLabel('Worktree');
  const filter = form.getByRole('searchbox');
  const branch = form.getByLabel('Branch name');
  await list.selectOption('/review');
  await filter.fill('free-branch');
  await list.selectOption('new');
  check(await branch.inputValue() === 'free-branch', 'the rejected suggestion survived a new filter');
  if (width === 320) {
    await branch.fill('');
    await filter.fill('another');
    check(await branch.inputValue() === '' && await start.isDisabled(), 'filtering replaced a cleared branch');
  }
  await correctedLaunch(page, fx, form, ids, 'Start');
  if (width >= 1100) await noModalSeen(page, 'rejected Start');
}

// The rejection arrives after the user left the page whose form asked for it. The
// toast names the action, and the next Start form offers the attempted fields once,
// with the reason until the user edits or submits it.
// A failure that may have started an agent offers only Check launch.
async function rejectedStartAfterLeaving(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 800 } });
  agentElsewhere(fx);
  await useSlowPolling(page);
  await openList(page);
  const form = page.locator('#sheet-start');
  const reopen = async () => {
    await page.click('#start-agent');
    await form.waitFor();
    await formIdle(page, '#sheet-start', 'reopened Start');
  };
  const leaveDuring = async (button, reply) => {
    fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
    await form.getByRole('button', { name: button, exact: true }).click();
    await until('the launch in flight', () => fx.held.length === 1);
    await page.evaluate((hash) => { window.location.hash = hash; }, detailHash());
    await until('the Start form is gone', async () => !await exists(page, '#sheet-start'));
    await fx.held.shift().fulfill(reply);
  };
  const rejection = { status: 409, json: { error: { code: 'launch_rejected', message: LAUNCH_REJECTED } } };
  const kept = 'No agent was started, but worktree review was kept: choose it under Worktree to use it.';
  const keptRejection = { status: 409, json: { error: { code: 'launch_rejected', message: kept } } };
  const reasons = async () => (await form.locator('[role=alert]').allTextContents()).join('|');
  const reason = async (text, where) => {
    const shown = await reasons();
    check(shown === text, `${where}: the form showed ${JSON.stringify(shown)}`);
  };
  const back = async () => {
    await page.goBack();
    await page.locator('#start-agent').waitFor();
  };

  // Unconfirmed: nothing but the saved launch, whose fields are not editable.
  await page.click('#start-agent');
  await fillNewBranch(form);
  await leaveDuring('Start agent', { status: 502, json: { error: { code: 'launch_failed', message: 'The reserved tab closed.' } } });
  await idle(page);
  await back();
  await reopen();
  const checkLaunch = form.getByRole('button', { name: 'Check launch' });
  check(await checkLaunch.isVisible() && await form.getByLabel('Provider').count() === 0 && launchPosts(fx) === 1,
    'an unconfirmed launch offered its fields again');
  await reason('', 'an unconfirmed launch');
  const saved = JSON.parse(await savedPendingLaunch(page)).body;

  // Its recheck is rejected, also after leaving.
  await leaveDuring('Check launch', rejection);
  await textUntil(page, '#toast', `Start agent did not start. ${LAUNCH_REJECTED}`, 'rejection after leaving the Start form');
  check(await savedPendingLaunch(page) === null, 'the departed Start stayed saved');
  await back();
  await reopen();
  await attemptedFields(form, 'reopened Start');
  check(launchPosts(fx) === 2, 'reopening Start sent a launch');
  await reason(`Start agent did not start. ${LAUNCH_REJECTED}`, 'reopened Start');
  await form.getByLabel('Branch name').fill('edited-branch');
  await reason('', 'an edited branch');
  check(await form.getByLabel('Branch name').inputValue() === 'edited-branch', 'clearing the reason undid the edit');

  // The fields are offered once; a later form starts empty, as after Cancel.
  await form.getByRole('button', { name: 'Cancel' }).click();
  await reopen();
  check(await form.getByLabel('Provider').inputValue() === '' && await form.getByLabel('Project').inputValue() === '', 'a later Start form kept old fields');
  await reason('', 'a later Start form');

  // The reason says which worktree was left behind. Choosing it ends the reason.
  await fillNewBranch(form);
  await leaveDuring('Start agent', keptRejection);
  await textUntil(page, '#toast', `Start agent did not start. ${kept}`, 'second rejection after leaving');
  await back();
  await reopen();
  await attemptedFields(form, 'reopened Start again');
  await reason(`Start agent did not start. ${kept}`, 'a kept worktree');
  await form.getByRole('searchbox').fill('review');
  await attemptedFields(form, 'filter after rejecting an edited branch');
  await form.getByLabel('Worktree').selectOption('/review');
  await reason('', 'a chosen worktree');
  check(await form.getByLabel('Worktree').inputValue() === '/review', 'clearing the reason undid the chosen worktree');

  // Submitting unchanged also ends it, and an unconfirmed answer does not bring it back.
  await form.getByLabel('Worktree').selectOption('new');
  await leaveDuring('Start agent', keptRejection);
  await until('the third rejection', async () => await savedPendingLaunch(page) === null);
  await back();
  await reopen();
  await reason(`Start agent did not start. ${kept}`, 'a third attempt');
  fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await until('the unchanged launch in flight', () => fx.held.length === 1);
  await reason('', 'a launch in flight');
  await fx.held.shift().fulfill({ status: 502, json: { error: { code: 'launch_failed', message: 'The reserved tab closed.' } } });
  await textUntil(page, '#sheet-start [role=alert]', 'The reserved tab closed.', 'an unconfirmed retry');
  await formIdle(page, '#sheet-start', 'an unconfirmed retry');
  check(!(await reasons()).includes('did not start'), 'an unconfirmed launch showed the earlier rejection');
  fx.fail.set('/api/agent/launch', rejectedOnce());
  await checkLaunch.click();
  await textUntil(page, '#sheet-start [role=alert]', LAUNCH_REJECTED, 'the rechecked retry');
  await attemptedFields(form, 'the rechecked retry');

  // The rejected project's lookup now fails before it can supply any options.
  await leaveDuring('Start agent', rejection);
  await until('rejection before project removal', async () => await savedPendingLaunch(page) === null);
  const posts = launchPosts(fx);
  fx.launchProject = 'Replacement';
  await back();
  await reopen();
  check(await form.getByLabel('Provider').inputValue() === ATTEMPTED.provider
    && await form.getByLabel('Branch name').inputValue() === ATTEMPTED.branch
    && await form.getByRole('button', { name: 'Start agent', exact: true }).isDisabled(),
    'a missing project lost the draft or allowed submission');
  await form.getByLabel('Project').selectOption(fx.launchProject);
  await form.getByLabel('Worktree').waitFor();
  const fields = await startFields(form);
  check(launchPosts(fx) === posts && JSON.stringify(fields) === JSON.stringify({ ...ATTEMPTED, project: fx.launchProject }),
    'selecting a replacement launched or changed the draft');
  await correctedLaunch(page, fx, form, fx.bodies('/api/agent/launch').map((body) => body.submission_id), 'reopened Start');
  check(fx.bodies('/api/agent/launch')[1].submission_id === saved.submission_id, 'Check launch changed the submission');
}

const rejectionReply = (status) => status === 409
  ? { status, json: { error: { code: 'launch_rejected', message: LAUNCH_REJECTED } } }
  : { status, json: { error: { code: 'invalid', message: 'Enter a valid Git branch name.' } } };
const rejectionText = (status) => rejectionReply(status).json.error.message;

/** The open form took over a rejection: it shows it alone, and nothing can be checked. */
async function rejectionTakenOver(page, fx, container, choices, posts, text, where) {
  await textUntil(page, `${container} [role=alert]`, text, where);
  await nothingMoreSent(page, fx, container, choices, posts, where);
  const form = page.locator(container);
  check((await form.locator('[role=alert]').allTextContents()).join('|') === text, `${where}: the form showed another error`);
  check(await form.getByRole('button', { name: 'Check launch' }).count() === 0
    && await form.getByRole('button', { name: 'Forget launch' }).count() === 0, `${where}: the form still held the launch`);
  check(await savedPendingLaunch(page) === null, `${where}: the launch stayed saved`);
  const toast = await page.evaluate(() => document.getElementById('toast')?.textContent.trim() ?? '');
  check(toast === '', `${where}: the rejection was also the toast ${toast}`);
  check(await focusInside(page, container.slice(1)), `${where}: focus left the form`);
}

/** Open a form while a launch is in flight: it offers Check launch and has read its choices. */
async function openHeldLaunch(page, fx, container, press) {
  const before = fx.count('/api/agent/launch-choices', 'GET');
  await press();
  await page.locator(container).getByRole('button', { name: 'Check launch' }).waitFor();
  await until('the reopened form read its choices', () => fx.count('/api/agent/launch-choices', 'GET') > before);
}

// The Start form is left and opened again before its launch is answered. The open form
// holds the saved launch, so it takes over the rejection, whatever it is doing then.
async function rejectedStartReopenedInFlight(open, status) {
  const { page, fx } = await open({ viewport: { width: 390, height: 800 } });
  agentElsewhere(fx);
  await useSlowPolling(page);
  await openList(page);
  const form = page.locator('#sheet-start');
  const checkLaunch = form.getByRole('button', { name: 'Check launch' });
  const text = `Start agent did not start. ${rejectionText(status)}`;
  const hold = () => fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
  const leaveAndReopen = async () => {
    hold();
    await form.getByRole('button', { name: 'Start agent', exact: true }).click();
    await until('the launch in flight', () => fx.held.length === 1);
    await page.evaluate((hash) => { window.location.hash = hash; }, detailHash());
    await until('the Start form is gone', async () => !await exists(page, '#sheet-start'));
    await page.goBack();
    await openHeldLaunch(page, fx, '#sheet-start', () => page.click('#start-agent'));
  };
  await page.click('#start-agent');
  await fillNewBranch(form);

  // Idle on Check launch.
  await leaveAndReopen();
  let choices = fx.count('/api/agent/launch-choices', 'GET');
  await fx.held.shift().fulfill(rejectionReply(status));
  await rejectionTakenOver(page, fx, '#sheet-start', choices, 1, text, 'reopened Start');
  await attemptedFields(form, 'reopened Start');

  // Asking whether to forget a launch that may be running.
  await leaveAndReopen();
  await form.getByRole('button', { name: 'Forget launch' }).click();
  await page.locator('#sheet-forget-launch').waitFor();
  choices = fx.count('/api/agent/launch-choices', 'GET');
  await fx.held.shift().fulfill(rejectionReply(status));
  await rejectionTakenOver(page, fx, '#sheet-start', choices, 2, text, 'Forget launch open');
  check(!await exists(page, '#sheet-forget-launch'), 'the form still warned that the agent may be running');
  await attemptedFields(form, 'Forget launch open');

  // Checking the launch itself. The lost recheck cannot replace the known outcome, and
  // the form waits for it before it can submit again.
  await leaveAndReopen();
  hold();
  await checkLaunch.click();
  await until('the recheck in flight', () => fx.held.length === 2);
  choices = fx.count('/api/agent/launch-choices', 'GET');
  await fx.held.shift().fulfill(rejectionReply(status));
  await textUntil(page, '#sheet-start [role=alert]', text, 'rejection during a recheck');
  check(await form.locator('button[type="submit"]').isDisabled(), 'the form could submit during its recheck');
  await fx.held.shift().abort('connectionrefused');
  await rejectionTakenOver(page, fx, '#sheet-start', choices, 4, text, 'lost recheck');
  await attemptedFields(form, 'lost recheck');
  await correctedLaunch(page, fx, form, fx.bodies('/api/agent/launch').map((body) => body.submission_id), 'reopened Start');
}

// The same for a Start held by an agent page's task, a phone Dupe reopened on a new
// agent page, and a toolbar Dupe whose recovery is opened from Fork.
async function rejectedAgentTaskReopenedInFlight(open, status) {
  const { page, fx } = await open({ viewport: { width: 390, height: 800 } });
  agentElsewhere(fx);
  await useSlowPolling(page);
  await openList(page);
  const form = page.locator('#sheet-start');
  await page.click('#start-agent');
  await fillNewBranch(form);
  fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await until('the launch in flight', () => fx.held.length === 1);
  await page.evaluate((hash) => { window.location.hash = hash; }, detailHash());
  await openHeldLaunch(page, fx, '#sheet-start', () => agentAction(page, 'dupe'));
  let choices = fx.count('/api/agent/launch-choices', 'GET');
  await fx.held.shift().fulfill(rejectionReply(status));
  await rejectionTakenOver(page, fx, '#sheet-start', choices, 1, `Start agent did not start. ${rejectionText(status)}`, 'Start held by Dupe');
  await form.getByRole('button', { name: 'Edit start form' }).click();
  await attemptedFields(form, 'Start held by Dupe');
  await form.getByRole('button', { name: 'Cancel' }).click();

  await openDetail(page);
  fx.fail.set('/api/agent/dupe', { mode: 'hold', times: 1 });
  await agentAction(page, 'dupe');
  await until('the Dupe in flight', () => fx.held.length === 1);
  await page.evaluate(() => { window.location.hash = '#/'; });
  await page.locator('#start-agent').waitFor();
  await page.goBack();
  await openHeldLaunch(page, fx, '#sheet-start', () => agentAction(page, 'dupe'));
  choices = fx.count('/api/agent/launch-choices', 'GET');
  await fx.held.shift().fulfill(rejectionReply(status));
  await rejectionTakenOver(page, fx, '#sheet-start', choices, 2, `Dupe did not start. ${rejectionText(status)}`, 'reopened Dupe');
  const [rejected] = fx.bodies('/api/agent/dupe');
  await form.getByRole('button', { name: 'Dupe agent', exact: true }).click();
  await textUntil(page, '.banners', 'Waiting for codex', 'Dupe after a rejection taken over');
  check(fx.count('/api/agent/dupe') === 2 && fx.bodies('/api/agent/dupe')[1].submission_id !== rejected.submission_id,
    'the new Dupe was sent more than once or reused the rejected submission');

  const toolbar = await openToolbarDetail(open, { width: 1280, height: 800 });
  toolbar.fx.fail.set('/api/agent/dupe', { mode: 'hold', times: 1 });
  await toolbar.page.click('#toolbar-dupe');
  await until('toolbar Dupe in flight', () => toolbar.fx.held.length === 1);
  await openHeldLaunch(toolbar.page, toolbar.fx, '#task-start', () => toolbar.page.click('#toolbar-fork'));
  choices = toolbar.fx.count('/api/agent/launch-choices', 'GET');
  await toolbar.fx.held.shift().fulfill(rejectionReply(status));
  await rejectionTakenOver(toolbar.page, toolbar.fx, '#task-start', choices, 1, `Dupe did not start. ${rejectionText(status)}`, 'toolbar Dupe held by Fork');
  await textUntil(toolbar.page, '.action-bar [role="alert"]', `Dupe did not start. ${rejectionText(status)}`, 'toolbar Dupe rejection');
}

async function recheckedStart(open, width) {
  const { page, fx } = await open({ viewport: { width, height: 800 } });
  const container = launchHost(width);
  agentElsewhere(fx);
  await useSlowPolling(page);
  await openList(page);
  await page.click('#start-agent');
  const form = page.locator(container);
  if (width === 320) {
    await fillStart(form, 'new');
    await form.getByRole('searchbox').fill(ATTEMPTED.branch);
  } else await fillNewBranch(form);
  fx.fail.set('/api/agent/launch', { mode: 'abort', times: 1 });
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await textUntil(page, `${container} [role=alert]`, 'Cannot reach', 'lost Start reply');
  const saved = await savedPendingLaunch(page);
  // A reload leaves only the saved submission to restore the fields from.
  await page.reload();
  await until('the app after a reload', () => exists(page, '#start-agent'), NAVIGATION_TIMEOUT);
  await page.click('#start-agent');
  const checkLaunch = form.getByRole('button', { name: 'Check launch' });

  // None of these says that the first POST started nothing.
  for (const [status, code, message] of [[502, 'launch_failed', 'The reserved tab closed.'], [400, 'invalid', 'Invalid request body'],
    [503, 'unavailable', 'Launch outcome unknown.']]) {
    fx.fail.set('/api/agent/launch', launchReplyOnce(status, code, message));
    await checkLaunch.click();
    await textUntil(page, `${container} [role=alert]`, message, `uncertain ${code}`);
    check(await checkLaunch.isVisible() && await savedPendingLaunch(page) === saved, `${code} gave up the saved launch`);
  }

  // Without storage to drop it from, the saved launch stays recoverable.
  await page.evaluate((key) => {
    window.__yinzOriginalRemoveItem = Storage.prototype.removeItem;
    Storage.prototype.removeItem = function (name) {
      if (name === key) throw new DOMException('Fixture storage failure', 'InvalidStateError');
      return window.__yinzOriginalRemoveItem.call(this, name);
    };
  }, PENDING_LAUNCH);
  fx.fail.set('/api/agent/launch', rejectedOnce());
  await checkLaunch.click();
  await textUntil(page, `${container} [role=alert]`, LAUNCH_REJECTED, 'rejection that storage kept');
  check(await checkLaunch.isVisible() && await savedPendingLaunch(page) === saved, 'failed removal lost Check launch');
  await page.evaluate(() => { Storage.prototype.removeItem = window.__yinzOriginalRemoveItem; });

  fx.fail.set('/api/agent/launch', rejectedOnce());
  const choices = fx.count('/api/agent/launch-choices', 'GET');
  const posts = launchPosts(fx);
  await checkLaunch.click();
  await until('the rejected launch unlocks the form', async () => await savedPendingLaunch(page) === null && await form.getByLabel('Provider').isVisible());
  await textUntil(page, `${container} [role=alert]`, LAUNCH_REJECTED, 'rejection found by Check launch');
  await nothingMoreSent(page, fx, container, choices, posts + 1, 'Check launch');
  await attemptedFields(form, 'Check launch');
  check(await focusInside(page, container.slice(1)), 'Check launch lost focus from the form');
  check(fx.bodies('/api/agent/launch').every((body) => JSON.stringify(body) === JSON.stringify(JSON.parse(saved).body)), 'Check launch changed the submission');
  await form.getByRole('searchbox').fill('free-branch');
  check(await form.getByLabel('Branch name').inputValue() === (width === 320 ? 'free-branch' : ATTEMPTED.branch),
    'Check launch lost the distinction between a suggestion and a branch edit');
  await correctedLaunch(page, fx, form, [JSON.parse(saved).body.submission_id], 'Check launch');
}

/** Press an agent action: the overflow menu on a phone, the toolbar elsewhere. */
async function agentAction(page, name) {
  await page.locator('#overflow-button, .action-toolbar').first().waitFor();
  if (await exists(page, '#overflow-button')) {
    await page.click('#overflow-button');
    await page.click('#action-' + name);
  } else await page.click('#toolbar-' + name);
}

/** Lose the reply of a Dupe, and leave its recovery open on the agent page. */
async function lostDupe(page, fx, width) {
  fx.fail.set('/api/agent/dupe', { mode: 'abort', times: 1 });
  await agentAction(page, 'dupe');
  if (width < 720) {
    await textUntil(page, '#sheet-start [role=alert]', 'Cannot reach', 'lost Dupe reply');
    await page.locator('#sheet-start').getByRole('button', { name: 'Cancel' }).click();
  } else await textUntil(page, '.action-bar [role="alert"]', 'Dupe was not confirmed', 'lost Dupe reply');
  await agentAction(page, 'dupe');
  await page.locator(launchHost(width)).getByRole('button', { name: 'Check launch' }).waitFor();
  check(fx.count('/api/agent/dupe') === 1, 'reopening a saved Dupe posted again');
  return fx.bodies('/api/agent/dupe')[0];
}

/** One press of Dupe agent sends one POST with a new submission ID. */
async function pressDupe(page, fx, container, rejected) {
  const posts = launchPosts(fx);
  await page.locator(container).getByRole('button', { name: 'Dupe agent', exact: true }).click();
  await textUntil(page, '.banners', 'Waiting for codex', 'Dupe after a rejection');
  const body = fx.bodies('/api/agent/dupe').at(-1);
  check(launchPosts(fx) === posts + 1 && fx.count('/api/agent/dupe') === posts + 1, `one press sent ${launchPosts(fx) - posts} POSTs`);
  check(body.submission_id !== rejected.submission_id && body.agent.session_id === REF7.session_id, 'the new Dupe reused the rejected submission');
}

async function dupeRejectionShown(page, container, where) {
  await textUntil(page, `${container} [role=alert]`, LAUNCH_REJECTED, `${where}: rejection`);
  check(await savedPendingLaunch(page) === null, `${where}: the rejected Dupe stayed saved`);
  const title = await page.evaluate((selector) => {
    const root = document.querySelector(selector);
    return document.getElementById(root.getAttribute('aria-labelledby'))?.textContent;
  }, container);
  check(title === 'Dupe agent', `${where}: task title ${title}`);
  check(await page.locator(container).getByRole('button', { name: 'Dupe agent', exact: true }).isEnabled(), `${where}: Dupe agent is disabled`);
}

async function rejectedSavedDupe(open, width) {
  const { page, fx } = await open({ viewport: { width, height: 800 } });
  await useSlowPolling(page);
  await openDetail(page);
  const container = launchHost(width);
  const lost = await lostDupe(page, fx, width);
  fx.fail.set('/api/agent/dupe', rejectedOnce());
  const choices = fx.count('/api/agent/launch-choices', 'GET');
  await page.locator(container).getByRole('button', { name: 'Check launch' }).click();
  await textUntil(page, `${container} [role=alert]`, LAUNCH_REJECTED, 'saved Dupe rejected');
  await nothingMoreSent(page, fx, container, choices, 2, 'saved Dupe');
  await dupeRejectionShown(page, container, 'saved Dupe');
  check(await focusInside(page, container.slice(1)), 'the rejected Dupe lost focus');
  if (width >= 1100) {
    for (const next of [1000, width]) {
      const before = fx.count('/api/agent/launch-choices', 'GET');
      await page.setViewportSize({ width: next, height: 800 });
      await page.locator(launchHost(next)).waitFor();
      await nothingMoreSent(page, fx, launchHost(next), before, 2, `saved Dupe at ${next}px`);
      await dupeRejectionShown(page, launchHost(next), `saved Dupe at ${next}px`);
    }
  }
  await pressDupe(page, fx, container, lost);
}

async function rejectedPhoneDupe(open, status) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  await useSlowPolling(page);
  await openDetail(page);
  const [reply, text] = status === 409 ? [rejectedOnce(), LAUNCH_REJECTED]
    : [launchReplyOnce(400, 'invalid', 'Invalid request body'), 'Invalid request body'];
  fx.fail.set('/api/agent/dupe', reply);
  await agentAction(page, 'dupe');
  await textUntil(page, '#sheet-start [role=alert]', text, 'first phone Dupe rejected');
  // One read for the press and one after its rejection.
  await nothingMoreSent(page, fx, '#sheet-start', 1, 1, 'phone Dupe');
  check(await savedPendingLaunch(page) === null, 'the rejected phone Dupe stayed saved');
  await pressDupe(page, fx, '#sheet-start', fx.bodies('/api/agent/dupe')[0]);
}

// A saved Start launch recovered from an agent page is neither a Dupe nor lost.
async function rejectedSavedStartOnAgent(open, width) {
  const { page, fx } = await open({ viewport: { width, height: 800 } });
  agentElsewhere(fx);
  await useSlowPolling(page);
  const container = launchHost(width);
  const form = page.locator(container);
  await openList(page);
  await page.click('#start-agent');
  await fillNewBranch(form);
  fx.fail.set('/api/agent/launch', { mode: 'abort', times: 1 });
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await textUntil(page, `${container} [role=alert]`, 'Cannot reach', 'lost Start reply');
  const [lost] = fx.bodies('/api/agent/launch');
  await form.getByRole('button', { name: 'Cancel' }).click();
  await openDetail(page);
  await agentAction(page, 'dupe');
  fx.fail.set('/api/agent/launch', rejectedOnce());
  const choices = fx.count('/api/agent/launch-choices', 'GET');
  await form.getByRole('button', { name: 'Check launch' }).click();
  await textUntil(page, `${container} [role=alert]`, LAUNCH_REJECTED, 'saved Start rejected on an agent page');
  await nothingMoreSent(page, fx, container, choices, 2, 'saved Start');
  check((await form.textContent()).includes('codex in Review · taken-branch'), 'the rejected Start lost its summary');
  check(await form.locator('button[type="submit"]').count() === 0 && await form.locator('form').getByRole('button', { name: 'Close' }).isVisible(),
    'a rejected Start offered a launch from the agent page');
  check(await savedPendingLaunch(page) === null && await focusInside(page, container.slice(1)), 'the rejected Start stayed saved or lost focus');
  const index = await page.evaluate(() => history.state.yinzIndex);
  const before = fx.count('/api/agent/launch-choices', 'GET');
  await form.getByRole('button', { name: 'Edit start form' }).click();
  await form.getByLabel('Provider').waitFor();
  await nothingMoreSent(page, fx, container, before, 2, 'Edit start form');
  await attemptedFields(form, 'Edit start form');
  check(await focusInside(page, container.slice(1)), 'Edit start form did not take focus');
  if (width < 720) {
    check(hashOf(page).startsWith('#/g/') && await page.evaluate(() => history.state.yinzIndex) === index + 1, 'the phone form did not open in a list entry');
  } else check(await exists(page, '.detail-page') && hashOf(page) === detailHash(), 'the form did not open beside the agent');
  const corrected = await correctedLaunch(page, fx, form, [lost.submission_id], 'Edit start form');
  check(corrected.group === lost.group, `the corrected launch moved from group ${lost.group} to ${corrected.group}`);
  check(fx.count('/api/agent/dupe') === 0 && fx.count('/api/agent/fork') === 0, 'a saved Start became a Dupe or Fork');
}

// A saved Dupe rejected from the Start form leaves that form alone. A saved Fork
// rejected from the Dupe task is only reported, and Fork keeps its provider.
async function rejectedSavedElsewhere(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  await useSlowPolling(page);
  await openDetail(page);
  const form = page.locator('#sheet-start');
  const submit = form.locator('button[type="submit"]');
  await lostDupe(page, fx, 320);
  await form.getByRole('button', { name: 'Cancel' }).click();
  await page.evaluate(() => { window.location.hash = '#/'; });
  await page.click('#start-agent');
  fx.fail.set('/api/agent/dupe', rejectedOnce());
  let choices = fx.count('/api/agent/launch-choices', 'GET');
  await form.getByRole('button', { name: 'Check launch' }).click();
  await textUntil(page, '#sheet-start [role=alert]', LAUNCH_REJECTED, 'saved Dupe rejected from Start');
  await nothingMoreSent(page, fx, '#sheet-start', choices, 2, 'saved Dupe from Start');
  check(await savedPendingLaunch(page) === null && await form.getByLabel('Provider').inputValue() === ''
    && await form.getByLabel('Project').inputValue() === '', 'a rejected Dupe changed the Start form');
  await fillStart(form);
  check(await submit.isEnabled(), 'the Start form stayed locked after a rejected Dupe');
  await form.getByRole('button', { name: 'Cancel' }).click();

  await openDetail(page);
  const loseFork = async () => {
    await agentAction(page, 'fork');
    await form.getByLabel('Provider').selectOption('cursor');
    fx.fail.set('/api/agent/fork', { mode: 'abort', times: 1 });
    await submit.click();
    await textUntil(page, '#sheet-start [role=alert]', 'Cannot reach', 'lost Fork reply');
    await form.getByRole('button', { name: 'Cancel' }).click();
  };
  await loseFork();
  await agentAction(page, 'dupe');
  fx.fail.set('/api/agent/fork', rejectedOnce());
  choices = fx.count('/api/agent/launch-choices', 'GET');
  await form.getByRole('button', { name: 'Check launch' }).click();
  await textUntil(page, '#sheet-start [role=alert]', LAUNCH_REJECTED, 'saved Fork rejected from Dupe');
  await nothingMoreSent(page, fx, '#sheet-start', choices, 4, 'saved Fork from Dupe');
  check((await form.textContent()).includes('Fork agent · cursor') && await submit.count() === 0
    && await form.getByRole('button', { name: 'Edit start form' }).count() === 0, 'a rejected Fork offered a launch from the Dupe task');
  await form.locator('form').getByRole('button', { name: 'Close' }).click();

  await loseFork();
  await agentAction(page, 'fork');
  fx.fail.set('/api/agent/fork', rejectedOnce());
  choices = fx.count('/api/agent/launch-choices', 'GET');
  await form.getByRole('button', { name: 'Check launch' }).click();
  await textUntil(page, '#sheet-start [role=alert]', LAUNCH_REJECTED, 'saved Fork rejected');
  await nothingMoreSent(page, fx, '#sheet-start', choices, 6, 'saved Fork');
  check(await form.getByLabel('Provider').inputValue() === 'cursor' && await submit.isEnabled(), 'the rejected Fork lost its provider');
  await submit.click();
  await textUntil(page, '.banners', 'Waiting for cursor', 'Fork after a rejection');
  check(launchPosts(fx) === 7 && new Set(fx.bodies('/api/agent/fork').map((body) => body.submission_id)).size === 3, 'the corrected Fork reused an ID');
}

// The rejection arrives after crossing 1100px replaced the form that asked for it.
async function rejectionAcrossRemount(open) {
  for (const [from, to] of [[1280, 1000], [1000, 1280]]) {
    const { page, fx } = await open({ viewport: { width: from, height: 800 } });
    await useSlowPolling(page);
    await openDetail(page);
    const lost = await lostDupe(page, fx, from);
    const choices = fx.count('/api/agent/launch-choices', 'GET');
    fx.fail.set('/api/agent/dupe', { mode: 'hold', times: 1 });
    await page.locator(launchHost(from)).getByRole('button', { name: 'Check launch' }).click();
    await until('the recheck in flight', () => fx.held.length === 1);
    await page.setViewportSize({ width: to, height: 800 });
    const form = page.locator(launchHost(to));
    await form.waitFor();
    check(await form.getByRole('button', { name: 'Check launch' }).isDisabled(), `the form at ${to}px can submit during the recheck`);
    await fx.held.shift().fulfill({ status: 409, json: { error: { code: 'launch_rejected', message: LAUNCH_REJECTED } } });
    await textUntil(page, `${launchHost(to)} [role=alert]`, LAUNCH_REJECTED, `rejection after crossing to ${to}px`);
    await nothingMoreSent(page, fx, launchHost(to), choices + 1, 2, `crossing to ${to}px`);
    await dupeRejectionShown(page, launchHost(to), `crossing to ${to}px`);
    await pressDupe(page, fx, launchHost(to), lost);
  }
}

// The toolbar sends Dupe and Fork without a form. A rejection there is reported in
// the toolbar with nothing left to check, or as a toast once the toolbar is gone.
async function rejectedToolbarLaunch(open) {
  const { page, fx } = await openToolbarDetail(open, { width: 1280, height: 800 });
  for (const [operation, reply, text] of [['dupe', rejectedOnce(), LAUNCH_REJECTED],
    ['fork', launchReplyOnce(400, 'invalid', 'Invalid request body'), 'Invalid request body']]) {
    fx.fail.set('/api/agent/' + operation, reply);
    await page.click('#toolbar-' + operation);
    if (operation === 'fork') await page.locator('#toolbar-fork-strip [data-provider="cursor"]').click();
    const label = operation === 'fork' ? 'Fork' : 'Dupe';
    await textUntil(page, '.action-bar [role="alert"]', `${label} did not start. ${text}`, `rejected toolbar ${label}`);
    check(await savedPendingLaunch(page) === null && !await exists(page, '#toolbar-check-launch'), `a rejected ${label} offered Check launch`);
    check(fx.count('/api/agent/' + operation) === 1, `a rejected ${label} was sent again`);
  }
  fx.fail.set('/api/agent/dupe', { mode: 'hold', times: 1 });
  await page.click('#toolbar-dupe');
  await until('toolbar Dupe in flight', () => fx.held.length === 1);
  await page.evaluate(() => { window.location.hash = '#/'; });
  await until('left the agent page', () => hashOf(page).startsWith('#/g/'));
  await fx.held.shift().fulfill({ status: 409, json: { error: { code: 'launch_rejected', message: LAUNCH_REJECTED } } });
  await textUntil(page, '#toast', `Dupe did not start. ${LAUNCH_REJECTED}`, 'rejection after leaving the agent');
  check(await savedPendingLaunch(page) === null && launchPosts(fx) === 3, 'the departed Dupe stayed saved or was sent again');
}

// Opening another agent replaces the whole agent page, toolbar included, while the
// launch is in flight. Its rejection still has to reach the user.
async function rejectedToolbarLaunchOnAnotherAgent(open) {
  const { page, fx } = await openToolbarDetail(open, { width: 1280, height: 800 });
  for (const [operation, to, status, code, text] of [['dupe', 'live:dev:8', 409, 'launch_rejected', LAUNCH_REJECTED],
    ['fork', AGENT_ID, 400, 'invalid', 'Invalid request body']]) {
    const label = operation === 'fork' ? 'Fork' : 'Dupe';
    const from = hashOf(page);
    fx.fail.set('/api/agent/' + operation, { mode: 'hold', times: 1 });
    await page.click('#toolbar-' + operation);
    if (operation === 'fork') await page.locator('#toolbar-fork-strip [data-provider="cursor"]').click();
    await until(`toolbar ${label} in flight`, () => fx.held.length === 1);
    await page.locator(`${cardSelector(to)} .agent-open-area`).click();
    await until(`${label}: the other agent opened`, async () => hashOf(page) !== from
      && await page.locator(`${cardSelector(to)} .agent-open-area[aria-current="page"]`).count() === 1);
    await fx.held.shift().fulfill({ status, json: { error: { code, message: text } } });
    await textUntil(page, '#toast', `${label} did not start. ${text}`, `rejected ${label} after opening another agent`);
    check(await savedPendingLaunch(page) === null && !await exists(page, '#toolbar-check-launch'), `the departed ${label} stayed saved`);
    check(fx.count('/api/agent/' + operation) === 1, `the departed ${label} was sent again`);
    await until(`${label} is available again`, () => page.locator('#toolbar-fork').isEnabled());
  }
}

// ---------------------------------------------------------------------------------------
// Desktop workbench: Split, the Term and Split fallbacks and the composer chord

const SPLIT_UNAVAILABLE = 'Actions are disabled while the agent is unavailable.';
const DESKTOP_TABS = 'tab-timeline,tab-term,tab-split';

/** The center's tabs, selection, panel and Split availability. */
async function centerState(page) {
  return page.evaluate(() => {
    const tabs = [...document.querySelectorAll('#detail-header [role="tablist"] [role="tab"]')];
    const panel = document.querySelector('.detail-body > [role="tabpanel"]');
    const split = document.getElementById('tab-split');
    const described = split?.getAttribute('aria-describedby');
    return {
      tabs: tabs.map((t) => t.id).join(),
      selected: tabs.filter((t) => t.getAttribute('aria-selected') === 'true').map((t) => t.id).join(),
      panel: panel?.id ?? null,
      labelled: panel ? panel.getAttribute('aria-labelledby') === panel.id.replace('panel-', 'tab-') : false,
      splitDisabled: split ? split.getAttribute('aria-disabled') === 'true' : null,
      splitReason: described ? document.getElementById(described)?.textContent ?? null : null,
      splitTitle: split?.getAttribute('title') ?? null,
      termDisabled: document.getElementById('tab-term')?.disabled ?? null,
      inspectorOpen: document.getElementById('inspector-toggle')?.getAttribute('aria-expanded') === 'true',
      term: !!document.querySelector('.term-host'),
      timeline: !!document.getElementById('timeline'),
      noLiveText: document.querySelector('.detail-body')?.textContent.includes('No live agent to read') ?? false,
    };
  });
}

async function expectCenter(page, expected, what, timeout = 10000) {
  let last = null;
  try {
    await until(what, async () => {
      last = await centerState(page);
      return last.labelled && !last.noLiveText && Object.entries(expected).every(([key, value]) => last[key] === value);
    }, timeout);
  } catch (e) {
    throw new Error(`${e.message}; center was ${JSON.stringify(last)}`);
  }
}

/** Remember the mounted Timeline and Term nodes, so later checks can tell a remount. */
const markPanes = (page) => page.evaluate(() => {
  window.__yinzTimelineNode = document.getElementById('timeline');
  window.__yinzTermNode = document.querySelector('.term-host');
});
const sameTerm = (page) => page.evaluate(() => !!window.__yinzTermNode && document.querySelector('.term-host') === window.__yinzTermNode);
const sameTimeline = (page) => page.evaluate(() => !!window.__yinzTimelineNode && document.getElementById('timeline') === window.__yinzTimelineNode);

/** Widths of the center panel, the Timeline pane and the Term pane. */
const paneWidths = (page) => page.evaluate(() => {
  const width = (sel) => Math.round(document.querySelector(sel)?.getBoundingClientRect().width ?? 0);
  return { panel: width('.detail-body > [role="tabpanel"]'), timeline: width('.detail-body .timeline-wrap'), term: width('.detail-body .screen-panel') };
});

/** The Term row at the top of its scrollport, in rows: unchanged by rescaling. */
const termReadingRow = (page) => page.evaluate(() => {
  const scroll = document.querySelector('.screen-scroll');
  const row = scroll.querySelector('.xterm-rows > :first-child').getBoundingClientRect();
  return (scroll.getBoundingClientRect().top - row.top) / row.height;
});
const termPinned = (page) => page.evaluate(() => {
  const scroll = document.querySelector('.screen-scroll');
  return scroll.scrollHeight > scroll.clientHeight + 20 && scroll.scrollHeight - scroll.clientHeight - scroll.scrollTop <= 2;
});

/** The first Timeline item in view and its offset from the top of the scrollport. */
const sameTop = (a, b) => a.key === b.key && Math.abs(a.offset - b.offset) <= 2;
const timelineTop = (page) => page.evaluate(() => {
  const el = document.getElementById('timeline');
  const box = el.getBoundingClientRect();
  const node = [...el.querySelectorAll('[data-key]')].find((n) => n.getBoundingClientRect().bottom > box.top);
  return { key: node.getAttribute('data-key'), offset: Math.round(node.getBoundingClientRect().top - box.top) };
});

let termCursor = 41;
function pushTermLine(socket, text) {
  termCursor += 1;
  socket.ws.send(JSON.stringify({ type: 'frame', terminal: { cols: 120, rows: 160, snapshot: false, cursor: `1-${termCursor}`,
    data: Buffer.from(`\r\n${text}`).toString('base64') } }));
}

async function desktopCheck(page, where) {
  await noClippedControls(page, where);
  await noHorizontalOverflow(page, where);
}

async function selectSplit(page, what) {
  const { inspectorOpen } = await centerState(page);
  await page.click('#tab-split');
  await expectCenter(page, { tabs: DESKTOP_TABS, selected: 'tab-split', panel: 'panel-split', inspectorOpen, term: true, timeline: true }, what);
  check(await activeId(page) === 'tab-split', `${what}: focus left the Split tab`);
}

async function desktopSplit(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  fx.termStream = true;
  fx.termRows = 160;
  // A Claude agent waiting on its terminal offers 'Respond in terminal'.
  fx.live = { ref: { id: AGENT_ID, kind: 'claude', session_id: 'conv-1' } };
  await openDetail(page);
  await expectInspector(page, true, 'the roomy band opens the inspector');
  await expectCenter(page, { tabs: DESKTOP_TABS, selected: 'tab-timeline', panel: 'panel-timeline', splitDisabled: false },
    'Timeline | Term | Split with Split available beside the open inspector');
  await until('timeline pinned at the bottom', async () => (await scrollState(page)).atBottom);
  await markPanes(page);
  await desktopCheck(page, 'desktop Timeline');

  // The inspector leaves less than 800px, so Split stacks the two panes.
  await selectSplit(page, 'Split from Timeline');
  check(hashOf(page) === detailHash('run-7', 'split'), `Split did not record tab=split: ${hashOf(page)}`);
  check(await sameTimeline(page), 'Timeline -> Split remounted the Timeline');
  await terminalFits(page);
  await until('Split pinned the Timeline', async () => (await scrollState(page)).atBottom);
  const stacked = await paneWidths(page);
  check(stacked.timeline === stacked.panel && stacked.term === stacked.panel, JSON.stringify(stacked));
  await desktopCheck(page, 'stacked Split with inspector');
  await setInspector(page, false);
  await terminalFits(page);
  const halves = await paneWidths(page);
  check(halves.panel >= 840 && Math.abs(halves.timeline * 1.5 - halves.term) <= 2 && halves.timeline >= 360
    && halves.timeline + halves.term <= halves.panel + 1, `Split does not give Term three fifths of the center: ${JSON.stringify(halves)}`);
  check(fx.sockets.length === 1, `Split opened ${fx.sockets.length} terminal sockets`);
  await markPanes(page);
  await desktopCheck(page, 'desktop Split');

  // Split -> Term -> Split keeps the one TermPanel and its stream.
  await page.click('#tab-term');
  await expectCenter(page, { selected: 'tab-term', panel: 'panel-term', timeline: false }, 'Term from Split');
  check(await sameTerm(page) && fx.sockets.length === 1, 'Split -> Term remounted the terminal');
  await page.click('#tab-split');
  await expectCenter(page, { selected: 'tab-split', panel: 'panel-split' }, 'Split from Term');
  check(await sameTerm(page) && fx.sockets.length === 1, 'Term -> Split remounted the terminal');
  await until('Split restores the pinned Timeline', async () => (await scrollState(page)).atBottom);
  await markPanes(page);
  const socket = fx.sockets[0];
  await until('the stream settles', () => page.locator('.screen-keys .quick-key').first().isEnabled());

  // Independent scrollports: new items keep a pinned Timeline at the bottom, a
  // scrolled-up one keeps its anchor, and Term output keeps each Term position.
  await until('Term pinned in Split', () => termPinned(page));
  fx.latest = 46;
  await until('delivered message 46', () => exists(page, '#timeline [data-key="e46"]'));
  pushTermLine(socket, 'Split line 1');
  await textUntil(page, '.xterm-rows', 'Split line 1', 'Term output in Split');
  await nextFrame(page);
  check((await scrollState(page)).atBottom && await termPinned(page), 'new output moved a pinned pane');
  await page.evaluate(() => { const el = document.getElementById('timeline'); el.scrollTop = Math.max(0, el.scrollTop - 500); });
  await nextFrame(page);
  const termScroll = await page.evaluate(() => document.querySelector('.screen-scroll').scrollTop);
  check(!(await scrollState(page)).atBottom && await termPinned(page), 'scrolling the Timeline moved the Term');
  const anchor = await timelineTop(page);
  fx.latest = 47;
  await until('New messages in the Split Timeline', () => exists(page, '#timeline-new'));
  check(sameTop(await timelineTop(page), anchor), 'a new item moved the Split Timeline anchor');
  check(await page.evaluate(() => document.querySelector('.screen-scroll').scrollTop) === termScroll, 'a Timeline item moved the Term');
  await page.evaluate(() => { document.querySelector('.screen-scroll').scrollTop = 120; });
  await nextFrame(page);
  const timelineScroll = (await scrollState(page)).top;
  const reading = await termReadingRow(page);
  pushTermLine(socket, 'Split line 2');
  await textUntil(page, '.xterm-rows', 'Split line 2', 'Term output while reading');
  await nextFrame(page);
  check(Math.abs(await termReadingRow(page) - reading) < 0.5 && (await scrollState(page)).top === timelineScroll,
    'Term output moved a reading pane');
  await desktopCheck(page, 'desktop Split while reading');

  // Inspector tools keep both panes mounted and preserve their scroll positions.
  const openers = [
    ['All keys', '#term-all-keys'],
    ['Send keys', '#toolbar-keys'],
    ['Reader', '.event-read'],
    ['Prompts', '#composer-prompts'],
    ['the inspector toggle', '#inspector-toggle'],
  ];
  for (const [name, opener] of openers) {
    if (opener === '.event-read') await page.locator('.event-read').scrollIntoViewIfNeeded();
    await nextFrame(page);
    const before = await timelineTop(page);
    const row = await termReadingRow(page);
    await page.click(opener);
    await expectCenter(page, { selected: 'tab-split', panel: 'panel-split', inspectorOpen: true, timeline: true }, `${name} keeps Split`);
    check(await sameTimeline(page), `${name} remounted the timeline`);
    check(hashOf(page) === detailHash('run-7', 'split'), `${name} rewrote tab=split: ${hashOf(page)}`);
    check(await sameTerm(page) && fx.sockets.length === 1, `${name} remounted the terminal`);
    await terminalFits(page);
    const full = await paneWidths(page);
    check(full.term >= full.panel - 1 && full.timeline >= full.panel - 1, `${name}: Split did not stack: ${JSON.stringify(full)}`);
    await until(`${name} keeps the Term reading row`, async () => Math.abs(await termReadingRow(page) - row) < 0.5);
    await desktopCheck(page, `${name} Split beside the inspector`);
    await page.click('#inspector-toggle');
    await expectCenter(page, { selected: 'tab-split', panel: 'panel-split', inspectorOpen: false, timeline: true }, `closing the inspector after ${name} keeps Split`);
    check(await sameTerm(page) && fx.sockets.length === 1, `closing the inspector after ${name} remounted the terminal`);
    await terminalFits(page);
    await until(`${name}: the Timeline anchor returns`, async () => sameTop(await timelineTop(page), before));
    await until(`${name}: the Term reading row returns`, async () => Math.abs(await termReadingRow(page) - row) < 0.5);
  }

  // Respond in terminal focuses the visible terminal instead of leaving Split.
  await page.getByRole('button', { name: 'Respond in terminal' }).click();
  await until('Respond in terminal focuses the Split Term', () => page.evaluate(() =>
    document.activeElement?.matches('#panel-split .xterm-helper-textarea')));
  check(hashOf(page) === detailHash('run-7', 'split'), 'Respond in terminal left Split');
  await desktopCheck(page, 'desktop Split after Respond in terminal');
}

async function desktopSplitTiers(open) {
  const { page, fx } = await open({ viewport: { width: 1440, height: 900 } });
  fx.termStream = true;
  const split = detailHash('run-7', 'split');
  await openApp(page, split);
  await expectInspector(page, true, 'a tab=split link at 1440px opens with the inspector');
  await expectCenter(page, { tabs: DESKTOP_TABS, selected: 'tab-split', panel: 'panel-split', splitDisabled: false, term: true },
    'a tab=split link shows both panes beside the open inspector');
  await terminalFits(page);
  await markPanes(page);
  await page.setViewportSize({ width: 1600, height: 900 });
  const sideBySide = await paneWidths(page);
  check(sideBySide.timeline >= 360 && sideBySide.term > sideBySide.timeline
    && sideBySide.timeline + sideBySide.term <= sideBySide.panel + 1,
    `Split beside the inspector at 1600px: ${JSON.stringify(sideBySide)}`);
  await page.press('#inspector-resizer', 'End');
  const narrow = await paneWidths(page);
  check(narrow.panel < 500 && narrow.timeline === narrow.panel && narrow.term === narrow.panel,
    `Split with the widest inspector: ${JSON.stringify(narrow)}`);
  await desktopCheck(page, 'Split with the widest inspector');
  check(await sameTimeline(page) && await sameTerm(page), 'resizing the inspector remounted a pane');
  await page.press('#inspector-resizer', 'Enter');
  await page.setViewportSize({ width: 1440, height: 900 });
  await setInspector(page, false);
  await expectCenter(page, { selected: 'tab-split', panel: 'panel-split', term: true, timeline: true }, 'hiding the inspector keeps Split');
  check(await sameTerm(page) && fx.sockets.length === 1, 'widening Split remounted the terminal');
  check((await paneWidths(page)).panel >= 1000, 'Split at 1440px does not have the full center');
  await desktopCheck(page, 'Split at 1440px');

  // Split leaves the inspector task in place, even during submission.
  await page.click('#tab-term');
  await page.click('#toolbar-move');
  await taskReady(page, 'task-move', 'Move agent', 'Move task beside Term');
  await selectSplit(page, 'Split keeps an idle Move');
  check(await exists(page, '#task-move') && await sameTerm(page), 'Split lost the Move task or remounted Term');
  await page.click('#tab-term');
  const move = page.locator('#task-move');
  await move.getByLabel('Group', { exact: true }).selectOption('4');
  await move.getByLabel('Tab', { exact: true }).selectOption('other');
  fx.fail.set('/api/agent/move', { mode: 'hold', times: 1 });
  await move.getByRole('button', { name: 'Move agent', exact: true }).click();
  await until('Move in flight', () => fx.held.length === 1);
  await selectSplit(page, 'Split keeps a busy Move');
  check(hashOf(page) === split && await exists(page, '#task-move'), 'Split lost the pending Move');
  await fx.held.shift().fulfill({ status: 200, json: { ok: true } });
  await textUntil(page, '#toast', 'Agent moved.', 'the held Move settles');
  await expectCenter(page, { splitDisabled: false }, 'Split is available once the Move settles');

  // Breakpoint fallbacks keep the hash and, at 720px and wider, the TermPanel.
  await page.setViewportSize({ width: 1240, height: 900 });
  await expectCenter(page, { tabs: DESKTOP_TABS, selected: 'tab-split', panel: 'panel-split', inspectorOpen: false },
    'the 1100-1279 band starts with the inspector closed and shows Split');
  check(await sameTerm(page), '1240px remounted the terminal');
  await desktopCheck(page, 'Split at 1240px');
  await page.setViewportSize({ width: 1150, height: 900 });
  await expectCenter(page, { tabs: DESKTOP_TABS, selected: 'tab-split', panel: 'panel-split', splitDisabled: false }, 'Split fits at 1150px');
  await desktopCheck(page, 'Split at 1150px');
  await setInspector(page, true);
  await expectCenter(page, { tabs: DESKTOP_TABS, selected: 'tab-split', panel: 'panel-split', inspectorOpen: true },
    'Split stays open with the inspector at 1150px');
  check(await sameTerm(page) && hashOf(page) === split, '1150px remounted the terminal or changed the hash');
  await page.setViewportSize({ width: 1100, height: 900 });
  await selectSplit(page, 'Split fits alongside the inspector at 1100px');
  await desktopCheck(page, 'Split at 1100px');
  await page.setViewportSize({ width: 1099, height: 900 });
  await expectCenter(page, { tabs: 'tab-timeline,tab-term', selected: 'tab-term', panel: 'panel-term' }, 'the drawer tier shows Term for tab=split');
  check(await sameTerm(page) && fx.sockets.length === 1, '1099px remounted the terminal');
  const [socket] = fx.sockets;
  for (const width of [719, 390]) {
    await page.setViewportSize({ width, height: 844 });
    await expectCenter(page, { tabs: 'tab-timeline,tab-term,tab-details', selected: 'tab-timeline', panel: 'panel-timeline', term: false },
      `phones show Timeline for tab=split at ${width}px`);
    check(hashOf(page) === split, `${width}px rewrote tab=split: ${hashOf(page)}`);
    await until(`the terminal socket closes at ${width}px`, () => socket.closed);
    await noHorizontalOverflow(page, `phone Timeline for tab=split at ${width}px`);
  }

  // A cold phone load of a live tab=split link shows Timeline and opens no terminal.
  {
    const phone = await open({ viewport: { width: 390, height: 844 } });
    phone.fx.termStream = true;
    await openDetail(phone.page, split);
    await expectCenter(phone.page, { tabs: 'tab-timeline,tab-term,tab-details', selected: 'tab-timeline', panel: 'panel-timeline', term: false },
      'a cold phone tab=split load shows Timeline');
    check(hashOf(phone.page) === split, 'the cold phone load rewrote tab=split');
    await idle(phone.page);
    check(phone.fx.sockets.length === 0 && phone.fx.count('/api/agent/term') === 0, 'the cold phone tab=split load opened a terminal');
  }

  await page.setViewportSize({ width: 1440, height: 900 });
  await expectInspector(page, true, 'widening to 1440px opens the inspector');
  await expectCenter(page, { tabs: DESKTOP_TABS, selected: 'tab-split', panel: 'panel-split', splitDisabled: false, term: true },
    'widening restores Split at 1440px');
  check(fx.sockets.length === 2, `widening past 720px did not reconnect the terminal (${fx.sockets.length} sockets)`);
  await setInspector(page, false);
  await expectCenter(page, { selected: 'tab-split', panel: 'panel-split' }, 'hiding the inspector keeps Split at 1440px');
  check(hashOf(page) === split, 'the round trip lost tab=split');
}

async function desktopSplitFallbacks(open) {
  const unavailable = { selected: 'tab-timeline', panel: 'panel-timeline', termDisabled: true, splitDisabled: true,
    splitReason: SPLIT_UNAVAILABLE, term: false };
  {
    const { page } = await open({ viewport: { width: 1280, height: 800 } });
    for (const tab of ['term', 'split']) {
      const stored = `${detailHash('run-6', tab)}&bind=0`;
      if (tab === 'term') await openDetail(page, stored);
      else await page.evaluate((hash) => { location.hash = hash; }, stored);
      await textUntil(page, '#timeline', 'Stored run-6 message', `stored tab=${tab} shows the run`);
      await expectCenter(page, { ...unavailable, tabs: DESKTOP_TABS }, `a stored tab=${tab} falls back to Timeline`);
      check(hashOf(page) === stored, `the stored fallback rewrote tab=${tab}`);
      check(!await exists(page, '#term-pending'), `a stored tab=${tab} waited for a live agent`);
      await desktopCheck(page, `stored tab=${tab}`);
    }
  }

  // A gone agent falls back from Split and from Term, and gets them back on return.
  {
    const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
    await openApp(page, detailHash('run-7', 'split'));
    await expectCenter(page, { selected: 'tab-split', panel: 'panel-split', inspectorOpen: true }, 'tab=split beside the inspector shows Split');
    await setInspector(page, false);
    await expectCenter(page, { selected: 'tab-split', panel: 'panel-split' }, 'Split once the inspector is hidden');
    fx.gone = true;
    await until('agent gone banner', () => exists(page, '#banner-agent-gone'));
    await expectCenter(page, unavailable, 'a gone agent falls back from Split to Timeline');
    await page.focus('#tab-split');
    await page.keyboard.press('Enter');
    await textUntil(page, '#toast', SPLIT_UNAVAILABLE, 'the unavailable Split explains itself');
    fx.gone = false;
    await expectCenter(page, { selected: 'tab-split', panel: 'panel-split', splitDisabled: false, term: true }, 'Split returns with the agent', 15000);
    await page.click('#tab-term');
    await expectCenter(page, { selected: 'tab-term', panel: 'panel-term', term: true }, 'Term');
    await terminalFits(page);
    await page.locator('.xterm-helper-textarea').focus();
    fx.gone = true;
    await expectCenter(page, unavailable, 'a gone agent falls back from Term to Timeline', 15000);
    await until('focus moves from the removed Term to the Timeline tab', async () => await activeId(page) === 'tab-timeline');
    check(hashOf(page) === detailHash('run-7', 'term'), 'the gone fallback rewrote tab=term');
    fx.gone = false;
    await expectCenter(page, { selected: 'tab-term', panel: 'panel-term', term: true }, 'Term returns with the agent', 15000);
  }

  // A rejected scoped peer falls back from Term.
  {
    const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
    const { published } = peerDetailRows(fx);
    fx.rows = [published];
    fx.fail.set('/api/agent/term', { mode: 'reply', times: 1, status: 409,
      body: { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } } });
    const hash = `#/a/${encodeURIComponent(published.detail_id)}?tab=term`;
    await openApp(page, hash);
    await until('the peer terminal read is rejected', () => fx.count('/api/agent/term') >= 1);
    await textUntil(page, '.banners', 'could not be verified', 'rejected peer banner');
    await expectCenter(page, { ...unavailable, tabs: DESKTOP_TABS }, 'a rejected peer falls back from Term to Timeline');
    check(hashOf(page) === hash, 'the rejected fallback rewrote tab=term');
  }

  // A pending bound tab=split holds a Term placeholder, then shows Split.
  {
    const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
    fx.termStream = true;
    fx.fail.set('/api/history', { mode: 'hold', times: 1 });
    await openApp(page, detailHash('run-7', 'split'));
    await until('history held', () => fx.held.length === 1);
    await expectCenter(page, { selected: 'tab-term', panel: 'panel-term', termDisabled: true, timeline: false }, 'a pending tab=split shows the Term placeholder');
    await textUntil(page, '#term-pending', 'Looking for the live agent', 'pending placeholder');
    await setInspector(page, false);
    await expectCenter(page, { selected: 'tab-term', panel: 'panel-term' }, 'a pending tab=split keeps the placeholder with the inspector hidden');
    fx.releaseHeld();
    await expectCenter(page, { selected: 'tab-split', panel: 'panel-split', term: true, timeline: true, splitDisabled: false },
      'the resolved agent shows Split', 15000);
    check(!await exists(page, '#term-pending'), 'the placeholder outlived the agent lookup');
  }
}

async function desktopComposerChord(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  fx.termStream = true;
  await openDetail(page);
  const input = page.locator('#composer-input');
  await until('enabled composer', () => input.isEnabled());
  const sent = () => fx.count('/api/agent/prompt', 'POST');
  const chordSend = async (chord, text, count) => {
    await input.focus();
    await page.keyboard.type(text);
    await page.keyboard.press(chord);
    await until(`${chord} sends`, () => sent() === count);
    check(fx.bodies('/api/agent/prompt').at(-1).text === text, `${chord} sent the wrong text`);
    await until(`${chord} clears the draft`, async () => await valueOf(page, '#composer-input') === '');
  };
  await chordSend('Control+Enter', 'Control chord prompt', 1);
  await chordSend('Meta+Enter', 'Meta chord prompt', 2);
  await desktopCheck(page, 'composer chord');

  // Repeat and IME keydowns never send.
  await input.focus();
  await page.keyboard.type('Guarded chord');
  for (const init of [{ repeat: true }, { isComposing: true }]) {
    for (const modifier of ['ctrlKey', 'metaKey']) await input.dispatchEvent('keydown', { key: 'Enter', [modifier]: true, ...init });
  }
  await nextFrame(page);
  check(sent() === 2 && await valueOf(page, '#composer-input') === 'Guarded chord', 'a repeat or IME chord sent the draft');

  // Nothing is sent while a send is in flight.
  fx.fail.set('/api/agent/prompt', { mode: 'hold', times: 1 });
  await page.keyboard.press('Control+Enter');
  await until('held send', () => fx.held.length === 1);
  await textUntil(page, '#submission-sending', 'Sending', 'sending state');
  await input.focus();
  await page.keyboard.press('Control+Enter');
  await page.keyboard.press('Meta+Enter');
  await nextFrame(page);
  check(sent() === 3, 'a chord sent while another send was in flight');
  const held = fx.bodies('/api/agent/prompt').at(-1);
  await fx.held.shift().fulfill({ status: 200, json: { response: { outcome: 'submitted', submission_id: held.submission_id,
    acknowledged: true, prompt_delivery: 'started' } } });
  await until('held send settles', async () => !await exists(page, '#submission-sending') && await valueOf(page, '#composer-input') === '');

  // Nothing is sent while an unconfirmed (uncertain) submission awaits a decision.
  fx.fail.set('/api/agent/prompt', { mode: 'abort', times: 1 });
  await input.focus();
  await page.keyboard.type('Uncertain chord');
  await page.keyboard.press('Control+Enter');
  await until('uncertain send', () => sent() === 4);
  await until('unconfirmed submission', () => exists(page, '#submission-unknown'));
  await input.focus();
  if (await valueOf(page, '#composer-input') === '') await page.keyboard.type('Blocked by the uncertain send');
  await page.keyboard.press('Control+Enter');
  await page.keyboard.press('Meta+Enter');
  await nextFrame(page);
  check(sent() === 4, 'a chord sent past an unconfirmed submission');
  await page.click('#submission-discard');
  await until('unconfirmed submission discarded', async () => !await exists(page, '#submission-unknown'));
  await input.fill('');

  // Nothing is sent while the agent cannot be prompted (the composer is blocked).
  fx.live = { can_prompt: false, prompt_unavailable: 'No conversation ID' };
  await fixturePoll(page, fx);
  await until('blocked composer', () => input.isDisabled());
  for (const modifier of ['ctrlKey', 'metaKey']) await input.dispatchEvent('keydown', { key: 'Enter', [modifier]: true });
  await nextFrame(page);
  check(sent() === 4, 'a chord sent from a blocked composer');
  fx.live = {};
  await fixturePoll(page, fx);
  await until('composer enabled again', () => input.isEnabled());

  // Enter still sends and Shift+Enter still inserts a newline.
  await input.focus();
  await page.keyboard.type('Line one');
  await page.keyboard.press('Shift+Enter');
  await page.keyboard.type('Line two');
  check(await valueOf(page, '#composer-input') === 'Line one\nLine two' && sent() === 4, 'Shift+Enter did not insert a newline');
  await page.keyboard.press('Enter');
  await until('Enter sends', () => sent() === 5);
  check(fx.bodies('/api/agent/prompt').at(-1).text === 'Line one\nLine two', 'Enter sent the wrong text');
  await until('Enter clears the draft', async () => await valueOf(page, '#composer-input') === '');

  // Control+Enter inside the Term, alone and in Split, goes to the pane.
  await input.focus();
  await page.keyboard.type('Draft beside the terminal');
  for (const tab of ['term', 'split']) {
    await page.click(`#tab-${tab}`);
    await expectCenter(page, { selected: `tab-${tab}`, panel: `panel-${tab}`, term: true }, `the ${tab} terminal`);
    await terminalFits(page);
    const terminal = page.locator('.xterm-helper-textarea');
    await until('stream input released', () => page.locator('.screen-keys .quick-key').first().isEnabled());
    const inputs = fx.sockets.at(-1).inputs.length;
    await terminal.focus();
    await page.keyboard.press('Control+Enter');
    await page.keyboard.press('Meta+Enter');
    await until(`the ${tab} terminal receives the keys`, () => fx.sockets.at(-1).inputs.length > inputs);
    check(sent() === 5 && await valueOf(page, '#composer-input') === 'Draft beside the terminal',
      `Control+Enter in the ${tab} terminal submitted the composer`);
  }
}

async function desktopWorkbenchSmoke(open) {
  for (const viewport of [{ width: 1280, height: 800 }, { width: 1440, height: 900 }]) {
    const where = (step) => `${viewport.width}x${viewport.height} ${step}`;
    const { page } = await open({ viewport });
    await openList(page);
    await until('implicit preview', () => exists(page, '#tab-term[aria-selected="true"]'));
    check(await exists(page, '#workbench-bar') && await exists(page, '#tab-groups-panel'), where('lacks the top bar or Tab Groups panel'));
    await expectInspector(page, true, where('inspector open'));
    await desktopCheck(page, where('workbench'));
    await page.click('#toolbar-interrupt');
    await until(where('inline Interrupt confirmation'), () => exists(page, '#toolbar-interrupt-confirm'));
    await desktopCheck(page, where('inline Interrupt'));
    await page.click('#toolbar-interrupt-cancel');
    await until(where('Interrupt disarmed'), () => exists(page, '#toolbar-interrupt'));
    for (const tab of ['info', 'reader', 'keys', 'prompts']) {
      await page.click(`#inspector-tab-${tab}`);
      await until(where(`inspector ${tab}`), async () => await page.getAttribute(`#inspector-tab-${tab}`, 'aria-selected') === 'true');
      await desktopCheck(page, where(`inspector ${tab}`));
    }
    await page.click('#toolbar-move');
    await taskReady(page, 'task-move', 'Move agent', where('Move task'));
    await desktopCheck(page, where('Move task'));
    await page.click('#inspector-task-back');
    await until(where('Move task closed'), async () => !await exists(page, '#task-move'));
    await selectSplit(page, where('Split'));
    await terminalFits(page);
    await desktopCheck(page, where('Split'));
    await page.click('#tab-term');
    await expectCenter(page, { selected: 'tab-term', panel: 'panel-term', inspectorOpen: true }, where('Term beside the inspector'));
    await desktopCheck(page, where('Term beside the inspector'));
  }
}

// ---------------------------------------------------------------------------------------
// Desktop experience: selection and command colors, Next, waiting agents, the reading
// column and answering (1100 px and wider).

const cardLink = (page, id) => page.locator(`${cardSelector(id)} .agent-open-area`);
const styleOf = (page, sel, ...names) => page.evaluate(([s, names]) => {
  const cs = getComputedStyle(document.querySelector(s));
  return names.map((name) => cs[name]);
}, [sel, names]);
const ACCENT = 'rgb(57, 255, 20)';
const WAITING = 'rgb(251, 191, 36)';

async function desktopUxColors(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const other = { tab_group: { id: 1, name: 'Other' } };
  fx.rows = [row(fx, AGENT_ID, 'waiting'), row(fx, 'live:dev:8', 'busy'), row(fx, 'live:dev:9', 'idle', other)];
  await openList(page);
  await expectSelection(page, fx.rows[0], 'term');
  await expectInspector(page, true);
  for (const sel of ['#tab-term', '#list-filter-all', '#tab-groups-panel .group-link[aria-current="page"]', '#inspector-toggle', '#inspector-tab-info']) {
    check((await styleOf(page, sel, 'backgroundColor'))[0] !== ACCENT, `${sel}: selection uses the primary action's solid accent`);
  }
  check((await styleOf(page, '#start-agent', 'backgroundColor'))[0] === ACCENT, 'Start agent lost its primary color');
  check((await styleOf(page, '#toolbar-close', 'backgroundColor'))[0] === 'rgba(0, 0, 0, 0)', 'Close is a solid block before its confirmation');

  const box = (sel) => page.locator(sel).first().evaluate((el) => JSON.stringify(el.getBoundingClientRect()));
  for (const [sel, painted] of [
    [`${cardSelector('live:dev:8')} .agent-open-area`, cardSelector('live:dev:8')],
    ['#tab-timeline'], [`${cardSelector(AGENT_ID)} .quick-key`], ['#tab-groups-panel .group-link:not([aria-current])'],
    ['#list-refresh'], ['#toolbar-close'],
  ]) {
    const target = painted ?? sel;
    await page.mouse.move(640, 799);
    const [before] = await styleOf(page, target, 'backgroundColor');
    const [geometry, border] = [await box(target), (await styleOf(page, target, 'borderLeftColor'))[0]];
    await page.hover(sel);
    check((await styleOf(page, target, 'backgroundColor'))[0] !== before, `${target}: no pointer feedback`);
    check(await box(target) === geometry, `${target}: hover moved or resized the control`);
    if (painted) check((await styleOf(page, target, 'borderLeftColor'))[0] === border, 'hover hid the card state color');
  }
  await page.mouse.move(640, 799);

  // The everyday commands sit at the left, the account commands at the far right.
  const edges = await page.evaluate(() => {
    const rect = (sel) => document.querySelector(sel).getBoundingClientRect();
    return { start: rect('#start-agent').right, all: rect('#logout-all').right, bar: rect('#workbench-bar').right };
  });
  check(edges.start < edges.bar / 2 && edges.bar - edges.all < 24, `command bar groups: ${JSON.stringify(edges)}`);
  const start = await box('#start-agent');
  await page.focus('#logout-all');
  await page.keyboard.press('Enter');
  await page.locator('.workbench-confirm').waitFor();
  check(await box('#start-agent') === start, 'the log-out confirmation moved the everyday commands');
  await page.keyboard.press('Escape');

  await cardLink(page, 'live:dev:8').focus();
  await page.keyboard.press('Enter');
  await until('Enter on a card focuses the detail', () => page.evaluate(() => document.activeElement?.matches('.detail-page')));
  const [offset, width] = await styleOf(page, '.detail-page', 'outlineOffset', 'outlineWidth');
  check(offset === '-3px' && width === '3px', `the detail focus ring would be clipped: ${width} at ${offset}`);
  await detailContrast(page, 'desktop colors');
  await detailContrast(page, 'desktop inspector colors', '#detail-inspector');
  await page.setViewportSize({ width: 1100, height: 720 });
  await nextFrame(page);
  await desktopCheck(page, '1100px command bar');
}

async function desktopUxNext(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const home = { tab_group: { id: 0, name: 'Home' } };
  const busy = row(fx, 'live:dev:8', 'busy', home);
  const first = row(fx, AGENT_ID, 'waiting', home);
  const second = row(fx, 'live:dev:10', 'waiting', home);
  const elsewhere = row(fx, 'live:dev:11', 'waiting', { tab_group: { id: 1, name: 'Elsewhere' } });
  fx.rows = [busy, first, second, elsewhere];
  await openList(page);
  await expectSelection(page, busy, 'timeline');
  const opens = async (agent, what) => {
    await expectSelection(page, agent, 'term');
    check(hashOf(page).startsWith(`#/a/${encodeURIComponent(agent.id)}`), `${what}: the agent was not opened`);
    await until(`${what}: focus on the opened card`, () => focusedListCardVisible(cardLink(page, agent.id)));
  };
  // A mouse press, whose focus alone draws nothing.
  await page.click('#list-next-waiting');
  await opens(first, 'first Next');
  check((await page.title()).startsWith('(3) ['), `an open agent hid the attention count: ${await page.title()}`);
  await page.fill('#composer-input', 'Draft for the first agent');
  await page.click('#list-next-waiting');
  await opens(second, 'second Next');
  check(await valueOf(page, '#composer-input') === '', 'the draft followed Next to another agent');
  await page.click(`${cardSelector(second.id)} .card-waiting-next`);
  await opens(elsewhere, 'Next from a card into another group');
  await page.click('#list-next-waiting');
  await opens(first, 'Next wraps');
  check(await valueOf(page, '#composer-input') === 'Draft for the first agent', 'Next lost a draft');

  // Opening a card directly still moves focus to the agent.
  await cardLink(page, second.id).focus();
  await page.keyboard.press('Enter');
  await until('a card opened directly focuses its detail', () => page.evaluate(() => document.activeElement?.matches('.detail-page')));
  // The agent after this card is the one on screen, but others still wait.
  await page.click(`${cardSelector(first.id)} .card-waiting-next`);
  await opens(second, 'Next from a card to the open agent');
  check(!(await textOf(page, '.toast-stack')).includes('No other waiting agent'), 'Next denied that other agents wait');

  fx.rows = [busy, { ...first, state: 'busy' }, second, { ...elsewhere, state: 'idle' }];
  await refreshFixture(page, fx, '/api/agents');
  const length = await page.evaluate(() => history.length);
  await page.click('#list-next-waiting');
  await textUntil(page, '.toast-stack', 'No other waiting agent to open.', 'Next on the only waiting agent');
  check(await page.evaluate(() => history.length) === length, 'Next on the open agent added a history entry');
  // A stored run of the only waiting agent is not that live agent.
  await page.evaluate((id) => { location.hash = `#/a/${encodeURIComponent(id)}?run=run-7&tab=timeline&bind=0`; }, second.id);
  await until('a stored run is open', () => page.evaluate(() => location.hash.includes('bind=0')));
  await page.click('#list-next-waiting');
  await until('Next opens the live agent from its stored run', () => page.evaluate(() => !location.hash.includes('bind=0')));
  // Nor is an earlier run of a peer without live controls its current run.
  const peer = row(fx, 'live:new-peer:7', 'waiting', { session: 'new-peer', tab_group_session: 'new-peer', current_session: false });
  fx.rows = [busy, peer];
  await refreshFixture(page, fx, '/api/agents');
  await page.click('#list-next-waiting');
  await until('Next opens the stored peer', () => hashOf(page).startsWith(`#/a/${encodeURIComponent(peer.id)}?run=run-7&`));
  await page.click('#details-previous');
  await until('the peer shows an earlier run', () => hashOf(page).includes('run=run-6'));
  await page.click('#list-next-waiting');
  await until('Next returns to the current run', () => hashOf(page).includes('run=run-7'));
  // An agent whose run is recorded after Next opened it keeps the focus on its card.
  fx.rows = [busy, { ...first, run: null }, second];
  await refreshFixture(page, fx, '/api/agents');
  await page.click('#list-next-waiting');
  await until('Next opens an agent without a run', () => page.evaluate((id) =>
    location.hash.startsWith(`#/a/${encodeURIComponent(id)}`) && !location.hash.includes('run='), first.id));
  await until('focus on the card of the agent without a run', () => focusedListCardVisible(cardLink(page, first.id)));
  fx.rows = [busy, first, second];
  await refreshFixture(page, fx, '/api/agents');
  await until('the recorded run joins the URL', () => page.evaluate(() => location.hash.includes('run=')));
  await nextFrame(page);
  check(await isFocused(cardLink(page, first.id)), 'the recorded run moved the focus off the opened card');
  await page.setViewportSize({ width: 1024, height: 768 });
  await until('the split title has no count', async () => (await page.title()).startsWith('['));
}

async function desktopUxNextReopensPeer(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await useSlowPolling(page, { list_ms: 600000, tail_ms: 600000 });
  const peer = { ...peerDetailRows(fx).published, run: 'peer-retained' };
  const others = Array.from({ length: 14 }, (_, i) => row(fx, `live:new-peer:${20 + i}`, 'busy', {
    session: peer.session, current_session: false, tab_group: peer.tab_group,
    detail_id: `peer-detail:v1:${(i + 16).toString(16).repeat(32)}`,
  }));
  fx.rows = [peer, ...others];
  await openList(page);
  await page.click('#list-next-waiting');
  await until('Next opens the peer', () => page.evaluate(() => location.hash.startsWith('#/a/')));
  await until('the peer is verified', () => page.locator('#composer-input').isEnabled());
  const opened = hashOf(page);

  fx.fail.set('/api/agent/keys', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'target_changed' } } });
  await page.locator(`${cardSelector(peer.id)} .quick-key`).first().click();
  await textUntil(page, '.detail-page .banners', 'The peer could not be verified', 'the peer is rejected');
  await idle(page);
  const length = await page.evaluate(() => history.length);
  await page.click('#list-next-waiting');
  await until('Next verifies the rejected peer again', () => page.locator('#composer-input').isEnabled());
  check(hashOf(page) === opened && await page.evaluate(() => history.length) === length, 'reopening the peer on screen navigated');
  check(await isFocused(cardLink(page, peer.id)), 'Next left the card of the reopened peer');

  // Reopening it from its card moves the focus to the agent, also after Next.
  fx.fail.set('/api/agent/keys', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'target_changed' } } });
  await page.locator(`${cardSelector(peer.id)} .quick-key`).first().click();
  await textUntil(page, '.detail-page .banners', 'The peer could not be verified', 'the peer is rejected again');
  await idle(page);
  await cardLink(page, peer.id).focus();
  await page.keyboard.press('Enter');
  await until('the card verifies the rejected peer again', () => page.locator('#composer-input').isEnabled());
  check(await page.evaluate(() => document.activeElement?.matches('.detail-page')), 'reopening from the card kept the focus on it');

  // Next stayed at the same URL, so this is the first navigation after it. The card is
  // in the middle of a list scrolled past the peer: revealing the peer would move it.
  const other = cardLink(page, others[7].id);
  const listTop = () => page.evaluate(() => document.querySelector('.list-page').scrollTop);
  await other.evaluate((el) => el.scrollIntoView({ block: 'center', behavior: 'instant' }));
  await nextFrame(page);
  const top = await listTop();
  check(await cardLink(page, peer.id).evaluate((el) =>
    el.getBoundingClientRect().bottom < el.closest('.list-page').getBoundingClientRect().top), 'the peer is still in view');
  await other.click();
  await until('another card opens', async () => hashOf(page) !== opened && await other.getAttribute('aria-current') === 'page');
  await until('the opened agent takes the focus', () => page.evaluate(() => document.activeElement?.matches('.detail-page')));
  await nextFrame(page);
  check(await listTop() === top, `the list jumped to the reopened peer: ${top} to ${await listTop()}`);
}

async function desktopUxSteadyCards(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const group = (id, name) => ({ tab_group: { id, name } });
  const rows = [AGENT_ID, 'live:dev:8', 'live:dev:9'].map((id) => row(fx, id, 'waiting', group(0, 'Home')));
  const other = row(fx, 'live:dev:20', 'idle', group(1, 'Other'));
  const added = row(fx, 'live:dev:30', 'waiting', group(0, 'Home'));
  const [a, b, c] = rows;
  const order = async (...agents) => JSON.stringify(await shownCards(page)) === JSON.stringify(agents.map((r) => r.id));
  fx.rows = [a, b, c, other];
  await openList(page);
  check(await order(a, b, c), 'unexpected starting order');
  const conversation = (r, id) => ({ ...r, ref: { ...r.ref, session_id: id } });
  const key = await page.locator(`${cardSelector(b.id)} .quick-key`).first().boundingBox();
  const at = [key.x + key.width / 2, key.y + key.height / 2];
  const under = () => page.evaluate(([x, y]) => document.elementFromPoint(x, y)?.closest('.agent-card')?.dataset.agentId, at);
  await page.mouse.move(at[0] - 2, at[1]);
  await page.mouse.move(...at);
  fx.rows = [added, c, row(fx, a.id, 'waiting', { ...group(0, 'Home'), title: 'Renamed while held' }), b, other];
  await refreshFixture(page, fx, '/api/agents');
  await textUntil(page, cardSelector(a.id), 'Renamed while held', 'held cards still update');
  check(await under() === b.id && await order(a, b, c, added), `a poll moved cards under the pointer: ${await shownCards(page)}`);
  // A new conversation changes the agent's binding, not its place.
  fx.rows = [added, c, conversation(a, 'conv-2'), b, other];
  await refreshFixture(page, fx, '/api/agents');
  check(await under() === b.id && await order(a, b, c, added), `a new conversation moved cards under the pointer: ${await shownCards(page)}`);
  // A touch leaves before its click, so a tap must not end the mouse's hold.
  await page.evaluate(() => document.getElementById('main').dispatchEvent(new PointerEvent('pointerleave', { pointerType: 'touch' })));
  await nextFrame(page);
  check(await under() === b.id && await order(a, b, c, added), `a tap moved cards under the pointer: ${await shownCards(page)}`);
  await cardLink(page, c.id).focus();
  await page.mouse.move(700, 400);
  await until('the server order returns when the pointer leaves', () => order(added, c, a, b));
  check(await isFocused(cardLink(page, c.id)), 'ending the hold dropped focus from the moved card');

  // Waiting agents in other groups neither appear nor vanish under the pointer.
  const waiting = (n) => ({ ...other, id: `live:dev:${n}`, ref: { ...other.ref, id: `live:dev:${n}` }, state: 'waiting' });
  await page.mouse.move(at[0] - 2, at[1]);
  await page.mouse.move(...at);
  const held = await under();
  fx.rows = [added, c, a, b, waiting(20)];
  await refreshFixture(page, fx, '/api/agents');
  check(!await exists(page, '#waiting-elsewhere') && await under() === held, 'a waiting agent elsewhere shifted the cards under the pointer');
  await page.mouse.move(700, 400);
  await until('it joins when the pointer leaves', () => exists(page, 'a.waiting-row'));
  await page.mouse.move(at[0] - 2, at[1]);
  await page.mouse.move(...at);
  const kept = await under();
  fx.rows = [added, c, a, b, conversation(waiting(20), 'conv-2')];
  await refreshFixture(page, fx, '/api/agents');
  check(await exists(page, 'a.waiting-row') && !await exists(page, '.waiting-row-gone'), 'a new conversation marked a waiting agent as answered');
  fx.rows = [added, c, a, b, other];
  await refreshFixture(page, fx, '/api/agents');
  await textUntil(page, '#waiting-elsewhere', 'No longer waiting', 'an answered agent leaves its row');
  check(!await exists(page, 'a.waiting-row') && await under() === kept, 'an answered agent elsewhere shifted the cards under the pointer');
  await page.mouse.move(700, 400);
  await until('the empty list leaves with the pointer', async () => !await exists(page, '#waiting-elsewhere'));

  // Keyboard focus alone never holds the order, and another group is not held.
  await page.mouse.move(...at);
  await switchGroup(page, 'browser-check', 1);
  await switchGroup(page, 'browser-check', 0);
  fx.rows = [a, b, c, other];
  await refreshFixture(page, fx, '/api/agents');
  await until('focus does not hold the order', () => order(a, b, c));
}

async function desktopUxElsewhere(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const now = Date.now();
  const at = (n, state, minutes, gid, extra = {}) => row(fx, `live:dev:${n}`, state, {
    tab_group: { id: gid, name: gid ? `Group ${gid}` : 'Home' }, last_hook_at_ms: now - minutes * 60000, ...extra });
  const idle = at(8, 'idle', 1, 0);
  const waits = [at(20, 'waiting', 5, 1, { title: `Newest ${XSS(9)}` }), at(21, 'waiting', 180, 2), at(22, 'waiting', 60, 1),
    at(23, 'waiting', 40, 2), at(24, 'waiting', 30, 1), at(25, 'waiting', 20, 2)];
  const closed = at(26, 'waiting', 500, 2, { ref: null, selectable: false, detail_id: null, run: null, current_session: false });
  fx.rows = [idle, ...waits, closed];
  await openList(page);
  const titles = () => page.locator('.waiting-row .waiting-row-title').allTextContents();
  const numbers = async () => (await titles()).map((text) => /^\[(\d+)\]/.exec(text)[1]).join();
  await until('four longest waits', async () => await numbers() === '21,22,23,24');
  check((await textOf(page, '.waiting-row')).includes('Group 2') && await textOf(page, '.waiting-row-age') === '3h',
    `row details: ${await textOf(page, '.waiting-row')}`);
  await page.click('#waiting-more');
  check(await numbers() === '21,22,23,24,25,20' && await page.getAttribute('#waiting-more', 'aria-expanded') === 'true', 'Show more did not list every agent');
  await noInjection(page);
  check(await page.locator('.list-page nav').count() === 1, 'the waiting list added a navigation landmark');
  await page.click('#list-filter-waiting');
  check(await exists(page, '#list-filter-empty') && await numbers() === '21,22,23,24,25,20', 'the filter hid agents in other groups');
  await page.click('#list-filter-all');

  await page.setViewportSize({ width: 1100, height: 720 });
  await nextFrame(page);
  await desktopCheck(page, 'waiting agents at 1100px');
  await page.setViewportSize({ width: 1280, height: 800 });
  // A new report updates the age in place, even with the mouse off the list.
  await page.mouse.move(700, 400);
  const fresh = { ...waits[1], last_hook_at_ms: now - 50 * 60000 };
  await page.locator('.waiting-row').first().focus();
  fx.rows = [idle, waits[0], fresh, ...waits.slice(2), closed];
  await refreshFixture(page, fx, '/api/agents');
  await until('the new report updates the first row', async () => await textOf(page, '.waiting-row-age') === '50m');
  check(await numbers() === '21,22,23,24,25,20', 'the new report moved waiting agents');
  check(await isFocused(page.locator('.waiting-row').first()), 'the new report dropped focus');
  fx.rows = [idle, ...waits, closed];
  await refreshFixture(page, fx, '/api/agents');
  await until('the original age returns', async () => await textOf(page, '.waiting-row-age') === '3h');
  await page.locator('.waiting-row').nth(1).focus();
  // A new run changes the link's address, not the agent.
  fx.rows = [idle, ...waits.map((r) => r === waits[2] ? { ...r, run: 'run-later' } : r), closed];
  await refreshFixture(page, fx, '/api/agents');
  await until('the row links to the new run', async () => (await page.locator('.waiting-row').nth(1).getAttribute('href')).includes('run-later'));
  check(await isFocused(page.locator('.waiting-row').nth(1)), 'a new run dropped focus from the waiting row');
  fx.rows = [idle, ...waits.filter((r) => r !== waits[2]), closed];
  await refreshFixture(page, fx, '/api/agents');
  await until('an answered row returns focus to the list', async () => await activeId(page) === 'main');

  await page.locator('.waiting-row').first().click();
  await expectSelection(page, waits[1], 'term');
  await until('the opened agent takes focus in its group', () => focusedListCardVisible(cardLink(page, waits[1].id)));
  check(!(await numbers()).includes('21') && (await numbers()).startsWith('24'), 'the shown group is still listed as another group');
  await page.locator('.waiting-row').first().focus();
  await page.setViewportSize({ width: 1024, height: 800 });
  await until('the waiting list stays at 1024px', async () => (await numbers()).startsWith('24'));
  await desktopCheck(page, 'waiting agents at 1024px');

  // Phones list three, and a row opens its agent like a card.
  await page.setViewportSize({ width: 390, height: 800 });
  await page.evaluate((hash) => { location.hash = hash; }, groupRoute('browser-check', 0));
  await until('three longest waits on a phone', async () => await numbers() === '21,23,24');
  await desktopCheck(page, 'waiting agents at 390px');
  await touchTargets(page, 'waiting agents at 390px', '#waiting-elsewhere');
  const rowHeights = await page.locator('.waiting-row').evaluateAll((rows) => rows.map((el) => el.getBoundingClientRect().height));
  check(rowHeights.every((height) => height >= 44), `phone waiting rows are too short: ${rowHeights}`);
  await page.locator('.waiting-row').first().press('Enter');
  await until('the row opens its agent with focus on the page', async () =>
    hashOf(page).startsWith(`#/a/${encodeURIComponent(waits[1].id)}?`) && await isFocused(page.locator('.detail-page')));
  await page.goBack();
  await until('Back returns to the group', async () => hashOf(page) === groupRoute('browser-check', 0) && await numbers() === '21,23,24');
}

async function desktopUxWaitingAge(open, coarse) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 }, hasTouch: coarse });
  const aged = row(fx, AGENT_ID, 'waiting', { last_hook_at_ms: Date.now() - 300000 });
  const unknown = row(fx, 'live:dev:9', 'waiting');
  fx.rows = [aged, unknown, row(fx, 'live:dev:10', 'idle', { last_hook_at_ms: Date.now() - 300000 })];
  await openList(page);
  check(await textOf(page, `${cardSelector(aged.id)} .badge-age`) === '5m', 'the waiting age is missing');
  check((await cardLink(page, aged.id).getAttribute('aria-label')).includes('waiting about 5 minutes'), 'the card name omits the waiting age');
  check(await page.locator('.badge-age').count() === 1, 'an unknown or idle age was shown');
  const rows = await page.evaluate((sel) => ['.card-actions', '.card-waiting-next'].map((part) => {
    const r = document.querySelector(`${sel} ${part}`).getBoundingClientRect();
    return { top: r.top, bottom: r.bottom };
  }), cardSelector(aged.id));
  check(rows[1].top < rows[0].bottom && rows[0].top < rows[1].bottom, `Next waiting agent still has its own row: ${JSON.stringify(rows)}`);
  await cardLink(page, aged.id).focus();
  await page.keyboard.press('Tab');
  check(await page.evaluate(() => document.activeElement.matches('.card-waiting-next')), 'Tab order no longer follows the card');
  // One session: its name is not repeated on screen, but stays in the group's name.
  const session = await page.locator('#tab-groups-panel .section-session').first().boundingBox();
  check(session.width <= 1 && (await textOf(page, '#agent-group-title')).includes('Session browser-check'), 'the single session line');
  if (coarse) await touchTargets(page, 'coarse waiting cards', '.list-main');
  await desktopCheck(page, 'waiting cards');
}

async function desktopUxHeader(open) {
  const { page } = await open({ viewport: { width: 1440, height: 900 } });
  await openDetail(page);
  for (const [width, height, most] of [[1100, 720, 80], [1280, 800, 112], [1440, 900, 80], [1920, 1080, 80]]) {
    const where = `compact header ${width}px`;
    await page.setViewportSize({ width, height });
    await nextFrame(page);
    const got = await page.evaluate(() => {
      const rect = (sel) => document.querySelector(sel).getBoundingClientRect();
      return { header: rect('#detail-header').height, focus: rect('#toolbar-focus').height, tab: rect('#tab-term').height,
        shared: rect('#toolbar-focus').top < rect('#tab-term').bottom && rect('#tab-term').top < rect('#toolbar-focus').bottom };
    });
    check(got.header <= most && got.focus === 32 && got.tab === 32, `${where}: ${JSON.stringify(got)}`);
    if (width !== 1280) check(got.shared, `${where}: the toolbar and tabs do not share a row`);
    await toolbarFit(page, where, 32);
    const slot = await page.locator('#toolbar-interrupt').boundingBox();
    await page.click('#toolbar-interrupt');
    await page.locator('#toolbar-interrupt-cancel').waitFor();
    const cancel = await page.locator('#toolbar-interrupt-cancel').boundingBox();
    check(['x', 'y', 'width', 'height'].every((k) => Math.abs(slot[k] - cancel[k]) < 1), `${where}: Cancel does not cover Interrupt's box`);
    await toolbarFit(page, `${where} armed`, 32);
    await page.click('#toolbar-interrupt-cancel');
  }
  await setInspector(page, false);
  await selectSplit(page, 'Split at 1920px');
  const dock = await page.evaluate(() => ['#panel-split', '#composer'].map((sel) => document.querySelector(sel).getBoundingClientRect().width));
  check(dock[0] - dock[1] < 24, `the prompt box does not span Split: ${dock}`);
  await page.click('#tab-timeline');
  await page.locator('#panel-timeline').waitFor();
  await nextFrame(page);
  const column = await page.evaluate(() => {
    const rect = (sel) => document.querySelector(sel).getBoundingClientRect();
    return { widest: Math.max(...[...document.querySelectorAll('#timeline .event')].map((el) => el.getBoundingClientRect().width)),
      composer: rect('#composer').width,
      scroll: rect('#timeline').right, pane: rect('.detail-page').right,
      left: rect('#timeline .event.kind-message').left - rect('#composer').left };
  });
  check(column.widest <= 900 && Math.abs(column.widest - column.composer) < 12 && Math.abs(column.scroll - column.pane) < 1 && Math.abs(column.left) < 12, `reading column: ${JSON.stringify(column)}`);
  await page.setViewportSize({ width: 1024, height: 768 });
  await nextFrame(page);
  await toolbarFit(page, 'split keeps full-size controls');
}

async function desktopUxTypography(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await openDetail(page);
  const measure = () => page.evaluate(() => {
    // The app inserts server HTML; this fixture stands in for rendered Markdown.
    const body = [...document.querySelectorAll('#timeline .event-body')].at(-1);
    body.innerHTML = '<div class="markdown"><h1>Title</h1><p>One</p><p>Two <code>x</code></p><ul><li>a</li><li>b</li></ul></div>';
    const [, one, two] = body.firstChild.children;
    const cs = (sel) => getComputedStyle(body.querySelector(sel));
    return { gap: two.getBoundingClientRect().top - one.getBoundingClientRect().bottom, h1: parseFloat(cs('h1').fontSize),
      top: parseFloat(cs('h1').marginTop), code: cs('code').backgroundColor };
  });
  const wide = await measure();
  check(Math.abs(wide.gap - 10) < 0.5 && wide.h1 === 18 && wide.top === 0 && wide.code !== 'rgba(0, 0, 0, 0)', `desktop Markdown: ${JSON.stringify(wide)}`);
  await page.setViewportSize({ width: 390, height: 844 });
  await nextFrame(page);
  const phone = await measure();
  check(Math.abs(phone.gap - wide.gap) < 0.5 && phone.h1 === wide.h1 && phone.top === 0 && phone.code === wide.code, `phone Markdown differs: ${JSON.stringify(phone)}`);
  check(!fx.problems.length, 'fixture problems');
}

const permissionPrompt = (token, input) => ({ token, permission: { kind: 'tool', name: 'Bash', input_preview: input } });

async function desktopUxDecision(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  fx.live = { run: 'run-7', ref: { ...REF7, kind: 'claude' }, state: 'busy' };
  await openDetail(page);
  await until('timeline pinned', async () => (await scrollState(page)).atBottom);
  const preview = JSON.stringify({ command: `cargo test \u202E&& git push`, description: 'Run tests' }, null, 2);
  const inView = () => page.evaluate(() => {
    const box = document.getElementById('timeline').getBoundingClientRect();
    const allow = [...document.querySelectorAll('.permission-card button')].at(-1).getBoundingClientRect();
    return allow.top >= box.top && allow.bottom <= box.bottom;
  });
  fx.live = { ...fx.live, state: 'waiting', pending_permission: permissionPrompt('one', preview) };
  await fixturePoll(page, fx);
  await page.locator('.permission-card').waitFor();
  check((await scrollState(page)).bottomGap <= 1 && await inView(), 'a new permission arrived below the pinned timeline');
  check(await textOf(page, '.permission-command') === 'cargo test \\u202E&& git push', 'the command is missing or unescaped');
  check(await textOf(page, '.permission-card pre') === preview.replace('\u202E', '\\u202E'), 'the full arguments changed');
  check((await styleOf(page, '.permission-card', 'borderTopColor'))[0] === WAITING, 'the card lacks the attention color');
  await detailContrast(page, 'permission card');
  await desktopCheck(page, 'permission card');

  delete fx.live.pending_permission;
  await fixturePoll(page, fx);
  await page.evaluate(() => { document.getElementById('timeline').scrollTop = 0; });
  await nextFrame(page);
  await page.focus('#composer-input');
  // A preview the server truncated is not JSON: only the preview itself is shown.
  fx.live = { ...fx.live, pending_permission: permissionPrompt('two', '{ "command": "cargo te…') };
  await fixturePoll(page, fx);
  await page.locator('#timeline-answer').waitFor();
  check((await scrollState(page)).top === 0 && await activeId(page) === 'composer-input', 'an arriving prompt moved the reader');
  check(!await exists(page, '.permission-command') && await exists(page, '.permission-card pre'), 'a truncated preview was parsed');
  await page.focus('#timeline-answer');
  await page.evaluate(() => { const el = document.getElementById('timeline'); el.scrollTop = el.scrollHeight; });
  await until('scrolling to the card hands it the focus', () => page.evaluate(() => document.activeElement.matches('.permission-card')));
  await page.evaluate(() => { document.getElementById('timeline').scrollTop = 0; });
  await page.locator('#timeline-answer').waitFor();
  await page.click('#timeline-answer');
  await until('Needs your answer reveals and focuses the card', async () => !await exists(page, '#timeline-answer') && await inView()
    && await page.evaluate(() => document.activeElement.matches('.permission-card')));

  // The reader scrolls away while the decision is sent. The submitted answer replaces
  // the card before any poll closes the prompt, so the history that follows is held.
  const answer = '/api/agent/question/answer';
  await idle(page);
  await holdResponse(page, answer);
  await page.locator('.permission-card').getByRole('button', { name: 'Allow once' }).click();
  await waitForHeldResponse(page);
  await page.evaluate(() => { document.getElementById('timeline').scrollTop = 0; });
  await page.focus('#timeline-answer');
  fx.fail.set('/api/history', { mode: 'hold', times: Infinity });
  await releaseResponse(page);
  await until('the submitted decision replaces the card', () => page.evaluate(() =>
    document.getElementById('timeline').textContent.includes('Decision submitted.')));
  await nextFrame(page);
  check((await scrollState(page)).top === 0, 'the submitted decision moved the reader');
  check(!await exists(page, '#timeline-answer'), 'Needs your answer outlived the submitted decision');
  check(await activeId(page) === 'tab-timeline', 'the removed Needs your answer dropped the focus');
  check(fx.count(answer) === 1, 'the decision was not sent once');
}

async function desktopUxAnswerFromTerm(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  fx.live = { run: 'run-7', ref: { ...REF7, kind: 'claude' }, pending_permission: permissionPrompt('one', '{}') };
  await openApp(page, detailHash('run-7', 'term'));
  await textUntil(page, '#answer-bar', 'Claude asks to use Bash.', 'Term names the waiting tool');
  await terminalFits(page);
  await desktopCheck(page, 'answer bar');
  await setInspector(page, false);
  await selectSplit(page, 'Split shows the card itself');
  check(!await exists(page, '#answer-bar') && await exists(page, '.permission-card'), 'Split repeats the answer bar');
  await page.click('#tab-term');
  await page.click('#answer-in-timeline');
  await until('the bar opens and focuses the card', () => page.evaluate(() =>
    !!document.getElementById('panel-timeline') && document.activeElement.matches('.permission-card')));
  check(!await exists(page, '#answer-bar'), 'the bar stayed over Timeline');

  await page.click('#tab-term');
  await page.focus('#answer-in-timeline');
  delete fx.live.pending_permission;
  await fixturePoll(page, fx);
  await until('a closed prompt removes the bar and keeps focus', async () => !await exists(page, '#answer-bar') && await activeId(page) === 'tab-term');
  fx.live.pending_question = { token: 'q', questions: [{ id: 'a', question: 'Which?', multiple: false, custom: false, options: [{ label: 'One' }] }] };
  await fixturePoll(page, fx);
  await textUntil(page, '#answer-bar', 'The agent has a question for you.', 'Term announces a question');
  await page.click('#answer-in-timeline');
  await until('the question form takes the focus by name', () => page.evaluate(() => document.activeElement.matches('.question-form')
    && document.activeElement.getAttribute('aria-label') === 'Question from the agent'));
  await page.click('#tab-term');
  await page.locator('#answer-bar').waitFor();
  await page.setViewportSize({ width: 1024, height: 768 });
  await desktopCheck(page, 'answer bar at 1024px');
  await page.setViewportSize({ width: 320, height: 640 });
  await textUntil(page, '#answer-bar', 'The agent has a question for you.', 'phones keep the answer bar');
  await desktopCheck(page, 'answer bar at 320px');
  await touchTargets(page, 'answer bar at 320px', '#answer-bar');
  await page.click('#answer-in-timeline');
  await until('the phone bar opens and focuses the question', () => page.evaluate(() => document.activeElement.matches('.question-form')));
  check(fx.count('/api/agent/question/answer') === 0 && fx.count('/api/agent/keys') === 0, 'pointing at the answer sent one');
}

async function desktopUxComposer(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const second = row(fx, 'live:dev:8', 'idle');
  fx.rows = [row(fx, AGENT_ID, 'waiting'), second];
  await openDetail(page);
  const placeholder = () => page.getAttribute('#composer-input', 'placeholder');
  check(await placeholder() === 'Message [7] · Enter sends', `composer guidance: ${await placeholder()}`);
  check(await page.getByLabel('Prompt', { exact: true }).count() === 1, 'the prompt box lost its label');
  await cardLink(page, second.id).click();
  await until('the guidance names the newly opened agent', async () => await placeholder() === 'Message [8] · Enter sends');
  await page.setViewportSize({ width: 1100, height: 720 });
  await page.click('#toolbar-keys');
  const heights = await page.locator('#inspector-panel-keys .quick-key').evaluateAll((keys) => keys.map((key) => key.getBoundingClientRect().height));
  check(heights.length === 19 && new Set(heights).size === 1, `a key label wrapped: ${heights}`);
  await page.setViewportSize({ width: 390, height: 844 });
  await until('phones keep an empty prompt box', async () => !await placeholder());
}

// Composer: what is typed, what is on its way and what was refused never mix.

const PROMPT_PATH = '/api/agent/prompt';
const sentTexts = (fx) => fx.bodies(PROMPT_PATH).map((body) => body.text);
const draftOf = (page) => valueOf(page, '#composer-input');
const noteOf = (page) => textOf(page, '#composer-note');

async function openComposer(open, { hash = detailHash(), viewport = { width: 1280, height: 800 }, setup } = {}) {
  const { page, fx, context } = await open({ viewport });
  setup?.(fx);
  await openApp(page, hash);
  await until('enabled composer', () => page.locator('#composer-input').isEnabled());
  await page.focus('#composer-input');
  return { page, fx, context };
}

async function holdPrompt(page, fx, press) {
  fx.fail.set(PROMPT_PATH, { mode: 'hold', times: 1 });
  await press();
  await until('the prompt request on its way', () => fx.held.length === 1);
}

function answerPrompt(fx, outcome, extra = {}) {
  const { submission_id } = fx.bodies(PROMPT_PATH).at(-1);
  return fx.held.shift().fulfill({ status: 200, json: { response: { outcome, submission_id, acknowledged: outcome === 'submitted',
    prompt_delivery: outcome === 'rejected' ? 'not_sent' : 'started', ...extra } } });
}

/**
 * A double press of Enter on `sel`, or in the prompt box without one. The page renders in between,
 * and its clock stands still so that a busy machine can not turn it into two presses.
 */
const doubleEnter = (page, sel = null) => page.evaluate(async (s) => {
  const now = performance.now();
  performance.now = () => now;
  const enter = () => document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
  if (s) document.querySelector(s).click();
  else enter();
  await new Promise((done) => requestAnimationFrame(() => setTimeout(done)));
  enter();
  delete performance.now;
}, sel);

async function polishSentMessage(open) {
  const { page, fx } = await openComposer(open);
  await until('timeline pinned at the bottom', async () => (await scrollState(page)).atBottom);
  const layout = () => page.evaluate(() => ['.composer-dock', '#composer-input', '#composer-send'].map((sel) => {
    const { x, y, width, height } = document.querySelector(sel).getBoundingClientRect();
    return [x, y, width, height].map(Math.round);
  }).join(' | '));
  await page.keyboard.type('First message');
  const before = await layout();
  await holdPrompt(page, fx, () => page.keyboard.press('Enter'));
  await textUntil(page, '.outgoing[data-outgoing="sending"]', 'First message', 'the message on its way in the Timeline');
  check(await draftOf(page) === '' && await activeId(page) === 'composer-input', 'the sent text stayed in the box or the focus left it');
  check(await page.getAttribute('#composer-send', 'aria-busy') === 'true' && (await textOf(page, '#composer-send')) === 'Send', 'Send does not show that it works');
  check((await textOf(page, '#submission-sending')).includes('Sending'), 'the sending status is not announced');
  check(await layout() === before, `sending moved the prompt row: ${before} -> ${await layout()}`);
  await until('the Timeline shows the message', async () => (await scrollState(page)).atBottom);

  // The next words are a message of their own, which only another press sends.
  await page.keyboard.type('Second message');
  check(await noteOf(page) === '', 'typing alone showed a refusal');
  await page.keyboard.press('Enter');
  await textUntil(page, '#composer-note', 'not sent yet', 'why Enter did not send');
  // It stays in sight until a timeline read that starts after the delivery succeeds.
  fx.fail.set('/api/history', { mode: 'hold', times: 1 });
  await answerPrompt(fx, 'submitted');
  await until('the delivery settles', async () => !await exists(page, '#submission-sending'));
  await until('the explanation leaves with its reason', async () => await noteOf(page) === '');
  await until('the read after the delivery', () => fx.held.length === 1);
  await textUntil(page, '.outgoing[data-outgoing="sent"]', 'First message', 'the delivered message before that read');
  check((await textOf(page, '.outgoing .event-meta')).replace(/\s+/g, ' ').trim() === 'You · Sent', 'a delivered message is still shown as on its way');
  fx.fail.set('/api/history', { mode: 'hold', times: 1 });
  fx.releaseHeld();
  await until('another read', () => fx.held.length === 1);
  check(await exists(page, '.outgoing'), 'a failed read removed the delivered message');
  fx.releaseHeld();
  await until('a successful read replaces it', async () => !await exists(page, '.outgoing'));
  await idle(page);
  check(await draftOf(page) === 'Second message' && sentTexts(fx).length === 1, 'the delivery sent or changed the next message');
  await page.keyboard.press('Enter');
  await until('the next message is sent on request', () => sentTexts(fx).length === 2);
  check(sentTexts(fx).join() === 'First message,Second message', `sent texts: ${sentTexts(fx)}`);
}

async function polishUndelivered(open) {
  const { page, fx } = await openComposer(open);
  await page.keyboard.type('Refused message');
  await holdPrompt(page, fx, () => page.keyboard.press('Enter'));
  await page.keyboard.type('Newer message');
  await answerPrompt(fx, 'rejected', { message: `Refused ${XSS(5)}` });
  await textUntil(page, '#submission-failed .submission-full', 'Refused message', 'the refused text beside newer text');
  check(await draftOf(page) === 'Newer message', 'the refused text changed the newer one');
  await page.reload();
  await until('the restored draft', async () => await draftOf(page) === 'Newer message', NAVIGATION_TIMEOUT);
  await until('actions after the reload', () => page.locator('#submission-put-back').isEnabled());
  await doubleEnter(page, '#submission-put-back');
  await until('both texts in order', async () => await draftOf(page) === 'Refused message\nNewer message');
  check(await activeId(page) === 'composer-input' && !await exists(page, '#submission-put-back'), 'the text can be put back twice');
  await idle(page);
  check(sentTexts(fx).length === 1, 'a double press on the button sent the text');

  // Uncertain, with newer text in the box: the panel holds all of the attempted text.
  const long = Array.from({ length: 12 }, (_, i) => `Uncertain line ${i + 1}`).join('\n');
  await page.fill('#composer-input', long);
  await holdPrompt(page, fx, () => page.keyboard.press('Enter'));
  await page.keyboard.type('Typed since');
  await fx.held.shift().abort();
  await until('all of the uncertain text', async () => await textOf(page, '#submission-unknown .submission-full') === long);
  await page.keyboard.press('Enter');
  await textUntil(page, '#composer-note', 'Retry or discard the previous message first', 'why the newer text waits');
  // A long draft under the panel keeps its end and Send in view.
  await page.keyboard.type(Array.from({ length: 30 }, () => 'more').join(' and more words '));
  for (const height of [800, 560]) {
    await page.setViewportSize({ width: 1280, height });
    await nextFrame(page);
    check(await page.evaluate(() => {
      const dock = document.querySelector('.composer-dock').getBoundingClientRect();
      return ['composer-send', 'composer-input'].every((id) => {
        const { top, bottom } = document.getElementById(id).getBoundingClientRect();
        return bottom <= dock.bottom + 1 && (id !== 'composer-send' || top >= dock.top);
      });
    }), `Send is out of view at ${height}px`);
  }
  // A phone on its side: the panel's buttons can still be scrolled into view.
  await page.setViewportSize({ width: 844, height: 390 });
  await page.focus('#submission-retry');
  await until('Retry can be reached in a low window', () => page.locator('#submission-retry').evaluate((el) => {
    el.scrollIntoView({ block: 'start' });
    const { left, top, width, height } = el.getBoundingClientRect();
    return document.elementFromPoint(left + width / 2, top + height / 2) === el;
  }));
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.fill('#composer-input', 'Typed since');
  await page.click('#submission-discard');
  await until('discarded', async () => !await exists(page, '#submission-unknown'));
  check(await draftOf(page) === 'Typed since', 'Discard changed the newer text');
  await page.focus('#composer-input');

  // A reload in the middle of a send returns the text and sends nothing.
  await holdPrompt(page, fx, () => page.keyboard.press('Enter'));
  await until('the box empties', async () => await draftOf(page) === '');
  await page.reload();
  await until('the uncertain attempt after a reload', () => exists(page, '#submission-unknown'), NAVIGATION_TIMEOUT);
  check(await draftOf(page) === 'Typed since', 'the reload lost the text');
  await idle(page);
  check(sentTexts(fx).length === 3, 'something was sent again');
}

async function polishQueuedMessage(open) {
  const { page, fx } = await openComposer(open, { setup: (f) => { f.live = { state: 'busy' }; f.prompt = 'steered'; } });
  await page.keyboard.type(`Queued ${XSS(6)}`);
  await page.keyboard.press('Enter');
  await textUntil(page, '.outgoing[data-outgoing="queued"]', 'pick it up at its next opportunity', 'the queued message');
  check((await textOf(page, '.outgoing')).includes(XSS(6)), 'the queued text is not shown as text');
  const reads = fx.count('/api/history');
  await until('two later reads', () => fx.count('/api/history') >= reads + 2);
  check(await exists(page, '.outgoing'), 'the queued message left before the agent took it up');
  // A prompt typed at the terminal is not the queued message.
  let taken = null;
  await editHistory(page, fx, (reply) => {
    for (const e of reply.events) {
      if (taken?.[e.revision]) Object.assign(e, { kind: 'prompt', markdown: taken[e.revision], html: `<p>${esc(taken[e.revision])}</p>` });
    }
  });
  const take = async (text) => {
    const revision = fx.latest + 1;
    taken = { ...taken, [revision]: text };
    fx.latest = revision;
    await until('the prompt in the timeline', () => exists(page, `[data-key="e${revision}"].kind-prompt`));
  };
  await take('Typed at the terminal');
  check(await exists(page, '.outgoing'), 'another prompt removed the queued message');
  await take(`Queued ${XSS(6)}`);
  await until('its own prompt settles the message', async () => !await exists(page, '.outgoing'));

  // The page has not read an earlier message's prompt yet when the next one is sent.
  const outgoing = () => page.locator('.outgoing .outgoing-text').allTextContents();
  const send = async (text) => {
    await page.keyboard.type(text);
    await page.keyboard.press('Enter');
    await until(`${text} in the queue`, async () => (await outgoing()).includes(text));
  };
  await send('Message A');
  await send('Message B');
  await take('Message A');
  await until('the first message leaves', async () => (await outgoing()).join() === 'Message B');
  const later = fx.count('/api/history');
  await until('two more reads', () => fx.count('/api/history') >= later + 2);
  check((await outgoing()).join() === 'Message B', "an earlier message's prompt removed the queued message");
  await take('Message B');
  await until('the second message leaves', async () => !await exists(page, '.outgoing'));

  await page.keyboard.type('Second in the queue');
  await page.keyboard.press('Enter');
  await textUntil(page, '.outgoing', 'Second in the queue', 'another queued message');
  fx.live = { state: 'idle' };
  await until('an idle agent settles the queue', async () => !await exists(page, '.outgoing'));
  check(sentTexts(fx).length === 4, 'the queue was sent again');
}

async function polishDraftAfterClear(open) {
  const { page, fx } = await openComposer(open, { setup: (f) => { f.prompt = 'command_sent'; } });
  await page.keyboard.type('/clear');
  await page.keyboard.press('Enter');
  await until('the command is delivered', async () => sentTexts(fx).length === 1 && !await exists(page, '#submission-sending'));
  await page.keyboard.type('Start on the parser');
  for (let i = 0; i < 'parser'.length; i += 1) await page.keyboard.press('ArrowLeft');
  await page.evaluate(() => { window.__box = document.getElementById('composer-input'); });
  fx.prompt = 'submitted';
  fx.retarget = true;
  await until('the new conversation', () => hashOf(page).includes('run-7b'));
  await page.keyboard.type('new ');
  check(await draftOf(page) === 'Start on the new parser', `the caret moved: ${await draftOf(page)}`);
  check(await page.evaluate(() => window.__box === document.activeElement), 'the box lost the focus');
  check(!await exists(page, '.stale-submissions') && await noteOf(page) === '', 'a new conversation after /clear asked for a decision');
  await page.keyboard.press('Enter');
  await until('the next message', () => sentTexts(fx).length === 2);
  check(fx.bodies(PROMPT_PATH)[1].agent.session_id === 'conv-2', 'the message went to the old conversation');
}

async function polishHeldDraft(open) {
  const { page, fx } = await openComposer(open);
  await page.keyboard.type('Written for the old conversation');
  fx.retarget = true;
  await until('the new conversation', () => hashOf(page).includes('run-7b'));
  check(await draftOf(page) === 'Written for the old conversation' && await activeId(page) === 'composer-input', 'the draft did not follow');
  await page.reload();
  await until('the draft after a reload', async () => await draftOf(page) === 'Written for the old conversation', NAVIGATION_TIMEOUT);
  await until('enabled composer', () => page.locator('#composer-send').isEnabled());
  await page.focus('#composer-input');
  await doubleEnter(page);
  await textUntil(page, '#composer-note', 'Press Enter again to send your draft there', 'the held draft');
  await idle(page);
  check(sentTexts(fx).length === 0, 'a held draft was sent');
  // The answer is the first press after the double-press limit.
  await until('a deliberate second press sends', async () => { await page.keyboard.press('Enter'); return sentTexts(fx).length === 1; });
  check(fx.bodies(PROMPT_PATH)[0].agent.session_id === 'conv-2', 'the message went to the old conversation');
  await until('delivered', async () => !await exists(page, '#submission-sending'));
  await page.keyboard.type('Next');
  await page.keyboard.press('Enter');
  await until('later messages are not held', () => sentTexts(fx).length === 2);
}

async function polishRestOfSentence(open) {
  const { page, fx } = await openComposer(open);
  await page.keyboard.type('Message without an answer');
  await holdPrompt(page, fx, () => page.keyboard.press('Enter'));
  await page.keyboard.type('Do not');
  await fx.held.shift().abort();
  await until('the uncertain message', () => exists(page, '#submission-unknown'));
  // That message keeps the draft where it is, so the sentence is split in two.
  fx.retarget = true;
  await until('the new conversation', () => hashOf(page).includes('run-7b'));
  await until('its empty prompt box', async () => await activeId(page) === 'composer-input' && await draftOf(page) === '');
  await page.keyboard.type(' delete the sources');
  await doubleEnter(page);
  await textUntil(page, '#composer-note', 'Press Enter again to send your draft there', 'the held rest');
  await idle(page);
  check(sentTexts(fx).length === 1, 'the rest of a sentence was sent');
  check((await textOf(page, '.stale-submissions')).includes('Do not'), 'the start of the sentence is gone');

  // Discard drops what the panel shows, and not what is in the box.
  await page.locator('.stale-submissions').getByRole('button', { name: 'Discard' }).click();
  await until('the panel is gone', async () => !await exists(page, '.stale-submissions'));
  check(await draftOf(page) === ' delete the sources', 'Discard changed the new draft');
}

async function polishDraftLeftBehind(open) {
  const { page, fx } = await openComposer(open);
  await page.keyboard.type('Not being typed');
  await page.focus('#tab-timeline');
  fx.retarget = true;
  await textUntil(page, '.stale-submissions', 'Not being typed', 'the draft in the panel');
  check(await draftOf(page) === '', 'a draft that is not being typed followed the agent');
  await page.click('.submission-adopt');
  await until('the draft on request', async () => await draftOf(page) === 'Not being typed');
  check(sentTexts(fx).length === 0, 'something was sent');
}

async function polishPreviewClaim(open) {
  const { page, fx } = await openComposer(open, { hash: '#/', setup: (f) => {
    f.rows = ['live:dev:21', 'live:dev:22'].map((id) => row(f, id, 'idle'));
  } });
  const own = `#/a/${encodeURIComponent('live:dev:21')}`;
  check(hashOf(page).startsWith('#/g/'), 'the list does not start with a preview');
  const entries = await page.evaluate(() => window.history.length);
  await page.keyboard.type('Rename the module');
  await until('the agent has its own URL', () => hashOf(page).startsWith(own));
  check(await page.evaluate(() => window.history.length) === entries, 'typing added a history entry');
  const reads = fx.count('/api/agents');
  fx.rows = fx.rows.slice(1);
  await until('the list without the agent', async () => fx.count('/api/agents') >= reads + 2 && !await exists(page, cardSelector('live:dev:21')));
  check(await draftOf(page) === 'Rename the module' && await activeId(page) === 'composer-input' && hashOf(page).startsWith(own),
    'the prompt box changed to another agent');
  await page.keyboard.press('Enter');
  await until('sent', () => sentTexts(fx).length === 1);
  check(fx.bodies(PROMPT_PATH)[0].agent.id === 'live:dev:21', 'the message went to another agent');
}

async function polishPreviewPastPrompt(open) {
  const { page, fx } = await openComposer(open, { hash: '#/' });
  await page.click('#composer-prompts');
  await until('past prompts', () => exists(page, '.prompt-item'));
  check(hashOf(page).startsWith('#/g/'), 'opening the prompts opened the agent');
  await doubleEnter(page, '.prompt-item');
  await until('the agent has its own URL', () => hashOf(page).startsWith(`#/a/${encodeURIComponent(AGENT_ID)}`));
  check(await draftOf(page) !== '' && await activeId(page) === 'composer-input', 'the prompt was not added');
  await idle(page);
  check(sentTexts(fx).length === 0, 'a double press on a past prompt sent it');
}

async function polishRefusedEnter(open) {
  const { page, fx } = await openComposer(open);
  await page.evaluate(() => {
    const box = document.getElementById('composer-input');
    box.setRangeText(`${String.fromCharCode(27)}[31mfailed`, 0, 0, 'end');
    box.dispatchEvent(new InputEvent('input', { bubbles: true }));
  });
  check(await noteOf(page) === '', 'the reason is shown before Enter');
  await page.keyboard.press('Enter');
  await textUntil(page, '#composer-note', 'Not sent. The prompt contains control characters.', 'why Enter did not send');
  check(await page.getAttribute('#composer-note', 'role') === 'status' && await activeId(page) === 'composer-input', 'the reason is not announced or moved the focus');
  await desktopCheck(page, 'a refused Enter');
  await page.keyboard.type('x');
  await until('an edit ends the reason', async () => await noteOf(page) === '');
  await page.fill('#composer-input', '   ');
  await page.keyboard.press('Enter');
  await nextFrame(page);
  check(await noteOf(page) === '' && sentTexts(fx).length === 0, 'a blank box asked for attention or sent');
}

async function polishSendKey(open) {
  const { page, fx, context } = await openComposer(open);
  const hint = () => page.getAttribute('#composer-input', 'placeholder');
  check(await hint() === 'Message [7] · Enter sends' && (await textOf(page, '#composer-send-key')) === 'Entersends', `the default key: ${await hint()}`);
  await page.click('#composer-send-key');
  await until('the chord is named', async () => /^Message \[7\] · (Ctrl|Cmd)\+Enter sends$/.test(await hint()));
  await page.focus('#composer-input');
  await page.keyboard.type('One');
  await page.keyboard.press('Enter');
  await page.keyboard.type('Two');
  check(await draftOf(page) === 'One\nTwo' && sentTexts(fx).length === 0, 'Enter sent although the chord was chosen');
  await page.locator('#composer-input').dispatchEvent('keydown', { key: 'Enter', ctrlKey: true, isComposing: true });
  await nextFrame(page);
  check(sentTexts(fx).length === 0, 'an IME commit sent the draft');
  await page.keyboard.press('Control+Enter');
  await until('the chord sends', () => sentTexts(fx)[0] === 'One\nTwo');
  await desktopCheck(page, 'the chord caption');

  // The choice belongs to the browser: it outlives a reload and reaches its other tabs.
  await page.reload();
  await until('the choice after a reload', async () => /\+Enter sends$/.test(await hint() || ''), NAVIGATION_TIMEOUT);
  const other = await context.newPage();
  await openApp(other, detailHash());
  await until('the choice in another tab', async () => /\+Enter sends$/.test(await other.getAttribute('#composer-input', 'placeholder') || ''));
  await other.click('#composer-send-key');
  await until('the change reaches the first tab', async () => await hint() === 'Message [7] · Enter sends');
  await other.close();
}

async function polishFittingBox(open) {
  const { page } = await openComposer(open);
  const size = () => page.locator('#composer-input').evaluate((el) => ({ height: el.clientHeight, content: el.scrollHeight, top: el.scrollTop }));
  const empty = await size();
  await page.keyboard.type('word '.repeat(9).trim());
  check((await size()).height === empty.height, `one line grew the box: ${JSON.stringify([empty, await size()])}`);
  let last = empty.height;
  for (const lines of [2, 3, 6]) {
    await page.fill('#composer-input', Array.from({ length: lines }, (_, i) => `Line ${i + 1}`).join('\n'));
    const now = await size();
    check(now.height > last && now.content <= now.height, `${lines} lines do not fit exactly: ${JSON.stringify(now)}`);
    last = now.height;
  }
  // Wrapped text and words longer than the box count as the lines they take.
  for (const text of ['wrapped words '.repeat(20), 'x'.repeat(300), 'Ends with a new line\n']) {
    await page.fill('#composer-input', text);
    const now = await size();
    check(now.content <= now.height && now.height > empty.height, `${JSON.stringify(text.slice(0, 14))} does not fit: ${JSON.stringify(now)}`);
  }
  await page.fill('#composer-input', Array.from({ length: 80 }, (_, i) => `Line ${i + 1}`).join('\n'));
  const full = await size();
  check(full.content > full.height && full.height <= 0.4 * 800 + 1, `the box has no limit: ${JSON.stringify(full)}`);
  await desktopCheck(page, 'a full prompt box');
  await page.fill('#composer-input', '');
  check((await size()).height === empty.height, 'the box stayed tall');
}

async function polishSendLook(open) {
  const { page } = await openComposer(open);
  const look = () => page.locator('#composer-send').evaluate((el) => {
    const { backgroundColor, color, opacity } = getComputedStyle(el);
    return { background: backgroundColor, color, opacity };
  });
  const off = await look();
  const ring = await page.locator('#composer-input').evaluate((el) => {
    const style = getComputedStyle(el);
    return { width: parseFloat(style.outlineWidth), offset: parseFloat(style.outlineOffset), kind: style.outlineStyle };
  });
  check(ring.kind !== 'none' && ring.width + ring.offset <= 0, `the dock clips the focus ring: ${JSON.stringify(ring)}`);
  await page.keyboard.type('Ready');
  await until('an enabled Send', () => page.locator('#composer-send').isEnabled());
  const on = await look();
  check(off.background !== on.background && off.color !== on.color && off.opacity === '1', `Send looks the same when it can not send: ${JSON.stringify({ off, on })}`);
}

// ---------------------------------------------------------------------------------------
// Desktop polish: loading and progress

const rectsOf = (page, selectors) => page.evaluate((list) => Object.fromEntries(list.map((sel) => {
  const box = document.querySelector(sel)?.getBoundingClientRect();
  return [sel, box ? [box.left, box.top, box.width, box.height].map((n) => Math.round(n)).join(' ') : null];
})), selectors);
const sameRects = (before, after, what) => {
  const moved = Object.keys(before).filter((key) => before[key] !== after[key]);
  check(!moved.length, `${what}: ${moved.map((key) => `${key} moved from ${before[key]} to ${after[key]}`).join('; ')}`);
};
const loadingTexts = (page, scope) => page.locator(`${scope} .loading`).allTextContents();
const heldRead = async (fx, pathname, what) => until(what, () => fx.held.length === 1 && fx.log.some((e) => e.path === pathname));
const answerHeld = (fx, pathname) => {
  const [status, json] = fixtureReply(fx, fx.log.findLast((e) => e.path === pathname));
  return fx.held.shift().fulfill({ status, json });
};
const CONNECTING = 'Still connecting to this agent.';
const agentPosts = (fx) => fx.log.filter((e) => e.method === 'POST' && e.path.startsWith('/api/agent/')).length;

async function polishSwitch(open) {
  for (const viewport of [{ width: 1100, height: 760 }, { width: 1440, height: 900 }]) {
    const { page, context, fx } = await open({ viewport });
    const second = row(fx, 'live:dev:8', 'busy', { title: 'Refactor parser' });
    fx.live = { state: 'busy', title: 'Refactor parser' };
    fx.rows = [row(fx, AGENT_ID, 'busy'), second];
    await openDetail(page, detailHash('run-8', 'timeline', second.id));
    await until('the second agent is ready', () => page.locator('#composer-input').isEnabled());
    await page.locator('#composer-input').fill('Draft for the second agent');
    await cardLink(page, AGENT_ID).click();
    await textUntil(page, '#timeline', `Message ${fx.latest}.`, 'the first agent');
    await page.reload(); // The second agent has no timeline in memory any more.
    await until('the first agent is ready', () => page.locator('#composer-input').isEnabled());
    if (viewport.width < 1280) await page.click('#inspector-toggle');

    fx.fail.set('/api/history', { mode: 'hold', times: 1, matches: (e) => e.query.get('agent') === second.id });
    await cardLink(page, second.id).click();
    await until('the first read of the second agent', () => fx.held.length === 1);
    await textUntil(page, '.composer-dock', 'Connecting to [8]…', 'the page says what it waits for');
    check(await textOf(page, '#detail-header .header-title') === '[8] Refactor parser', 'the clicked card did not fill the header');
    check((await textOf(page, '.detail-summary .state-badge')).includes('Working'), 'the clicked card did not fill the state');
    const center = await textOf(page, '.detail-page');
    check(!/unavailable|Discard|Draft|Looking for/.test(center), `a page that only loads says otherwise: ${center}`);
    check(!await exists(page, '#composer-input, .action-toolbar, .stale-submissions'), 'a control works before the first read');
    check(await page.getAttribute('#tab-split', 'title') === CONNECTING, 'Split gives a reason that nobody knows yet');
    check((await loadingTexts(page, '#timeline')).join() === 'Loading timeline…', 'the timeline does not say that it loads');
    const inspector = '#detail-inspector';
    check((await loadingTexts(page, inspector)).join() === 'Loading usage…,Loading agent information…,Loading run details…', 'Info states a result before the answer');
    check(!await exists(page, '#details-latest'), 'Latest is offered before there are details');
    await page.click('#inspector-tab-keys');
    await textUntil(page, inspector, CONNECTING, 'Keys wait for the first read');
    await page.click('#inspector-tab-prompts');
    check((await loadingTexts(page, inspector)).join() === 'Loading past prompts…' && !await exists(page, '#prompts-unavailable'), 'Prompts call the agent unavailable');
    await page.click('#inspector-tab-info');

    // The held places look like the controls that take them, but none of them works.
    const held = page.locator('.toolbar-placeholder button, .composer-pending button');
    check(await held.count() === 9 && !(await held.evaluateAll((all) => all.filter((b) => !b.disabled)))
      .length, 'a held place can be pressed');
    for (const name of ['Interrupt', 'Close', 'Send']) {
      const box = await held.filter({ hasText: name }).first().boundingBox();
      await page.mouse.dblclick(box.x + box.width / 2, box.y + box.height / 2);
    }
    const posts = agentPosts(fx);
    check(posts === 0, 'pressing a held place sent something');
    check((await styleOf(page, '.held-close', 'opacity'))[0] === '0.5', 'Close looks ready');
    await page.focus('#inspector-toggle');
    await page.keyboard.press('Tab');
    check(!await page.evaluate(() => !!document.activeElement.closest('.action-bar, .composer-dock')), 'a held place takes the focus');

    const places = ['#tab-timeline', '#tab-term', '#tab-split', '.detail-body', '.composer-dock', '.composer-dock .composer-send', '.action-bar',
      '.action-bar .interrupt-slot', '.action-bar .button-danger'];
    const before = await rectsOf(page, places);
    check(Object.values(before).every(Boolean), `a place is not held: ${JSON.stringify(before)}`);
    await desktopCheck(page, 'connecting');
    await answerHeld(fx, '/api/history');
    await until('the second agent is ready', () => page.locator('#composer-input').isEnabled());
    check(await valueOf(page, '#composer-input') === 'Draft for the second agent', 'the draft was lost on the way');
    check(!await exists(page, '.toolbar-placeholder, .composer-pending, .stale-submissions'), 'a held place stayed');
    sameRects(before, await rectsOf(page, places), `connecting at ${viewport.width}px`);
    check(await page.getAttribute('#tab-split', 'title') !== CONNECTING, 'the Split reason outlived the first read');

    // A card that shows another run does not speak for this one.
    fx.fail.set('/api/history', { mode: 'hold', times: 1, matches: (e) => e.query.get('run') === 'run-old' });
    await page.goto(`${ORIGIN}/${detailHash('run-old', 'timeline', second.id)}`);
    await until('the first read of the older run', () => fx.held.length === 1);
    await textUntil(page, '.composer-dock', 'Connecting to the agent…', 'an unknown agent');
    check(await textOf(page, '#detail-header .header-title') === second.id, 'a card for another run filled the header');
    check(!await exists(page, '.detail-summary .state-badge'), 'a card for another run filled the state');
    await answerHeld(fx, '/api/history');
    await context.close();
  }

  // A phone has no toolbar and no prompt box to hold a place for.
  const { page, fx } = await open();
  const second = row(fx, 'live:dev:8', 'busy', { title: 'Refactor parser' });
  fx.rows = [second];
  await openDetail(page, detailHash('run-8', 'timeline', second.id));
  await page.locator('#composer-input').fill('Draft on a phone');
  await openList(page);
  fx.fail.set('/api/history', { mode: 'hold', times: 1 });
  await page.reload();
  await cardLink(page, second.id).click();
  await until('the first read on a phone', () => fx.held.length === 1);
  await textUntil(page, '#detail-header .header-title', '[8] Refactor parser', 'the phone header');
  check(!await exists(page, '.composer-dock, .action-bar') && !/Discard|unavailable/.test(await textOf(page, '.detail-page')),
    'a phone calls a loading agent unavailable');
  await answerHeld(fx, '/api/history');
  await until('the phone draft', async () => await valueOf(page, '#composer-input') === 'Draft on a phone');
}

async function polishPeerSwitch(open) {
  const { page, fx } = await open({ viewport: { width: 1440, height: 900 } });
  const peer = row(fx, 'live:peer:9', 'idle', { current_session: false, session: 'peer', host: 'box', title: 'Peer agent', detail_id: peerSelector('9') });
  fx.rows = [row(fx, AGENT_ID, 'waiting'), peer];
  await openDetail(page);
  await until('the first agent is ready', () => page.locator('#composer-input').isEnabled());
  fx.fail.set('/api/history', { mode: 'hold', times: 1, matches: (e) => e.query.get('agent') === peer.detail_id });
  await page.locator('#tab-groups-panel a').filter({ hasText: 'peer' }).click();
  await until('the first read of the peer', () => fx.held.length === 1);
  await textUntil(page, '.composer-dock', 'Connecting to [9]…', 'the peer connects');
  check(await textOf(page, '#detail-header .header-title') === '[9] Peer agent', 'the peer card did not fill the header');
  const places = ['.action-bar', '.action-bar .action-focus', '.action-bar .interrupt-slot', '.action-note', '#tab-timeline', '.detail-body', '.composer-dock'];
  const before = await rectsOf(page, places);
  const note = await textOf(page, '.action-note');
  check(note.includes('belong to session peer') && await textOf(page, '.action-bar .action-focus') === 'Focus → peer', 'the held places are not those of a peer');
  await answerHeld(fx, '/api/history');
  await until('the peer is ready', () => page.locator('#composer-input').isEnabled());
  sameRects(before, await rectsOf(page, places), 'connecting to a peer');
}

async function polishSavedText(open) {
  const { page, fx } = await open({ viewport: { width: 1440, height: 900 } });
  const second = row(fx, 'live:dev:8', 'idle');
  fx.rows = [row(fx, AGENT_ID, 'idle'), second];
  fx.live.state = 'idle';
  await openDetail(page);
  const dock = '.stale-submissions';
  const discard = page.locator(`${dock} .submission-discard-stale`);

  // A prompt on its way to an agent that goes away is neither uncertain nor lost yet.
  fx.fail.set('/api/agent/prompt', { mode: 'hold', times: 1 });
  await page.locator('#composer-input').fill('A prompt on its way');
  await page.click('#composer-send');
  await until('the prompt is on its way', () => fx.held.length === 1);
  fx.gone = true;
  await textUntil(page, dock, 'Sending…', 'the prompt is still on its way');
  check((await textOf(page, dock)).includes('A prompt on its way') && await page.locator(`${dock} button`).count() === 0,
    'a prompt that is still being sent looks unsent');
  fx.releaseHeld();
  await textUntil(page, dock, 'cannot be retried now', 'the lost prompt');
  await discard.focus();
  await page.keyboard.press('Enter');
  await until('the attempt is discarded', async () => !await exists(page, dock));
  check(await activeId(page) === 'tab-timeline', 'Discard dropped the focus');
  check(fx.count('/api/agent/prompt') === 1, 'the prompt was sent again');

  // A draft alone can be discarded too.
  fx.gone = false;
  await until('the agent is back', () => page.locator('#composer-input').isEnabled(), 40000);
  await page.locator('#composer-input').fill('A draft alone');
  fx.gone = true;
  await textUntil(page, dock, 'A draft alone', 'the draft of an agent that is gone', 40000);
  await discard.click();
  await until('the draft is discarded', async () => !await exists(page, dock));
  await page.reload();
  await until('the agent is still gone', () => exists(page, '#banner-agent-gone'));
  check(!await exists(page, dock), 'the discarded draft came back');
  check(fx.count('/api/agent/prompt') === 1, 'a discarded draft was sent');
}

async function polishFailedRead(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await openDetail(page);
  await page.locator('#composer-input').fill('Text that must stay in reach');
  await idle(page);
  const down = { mode: 'reply', times: Infinity, status: 503, body: { error: { code: 'busy', message: 'Service is starting.' } } };
  fx.fail.set('/api/history', down);
  await page.reload();
  await textUntil(page, '#timeline', 'Could not load this conversation.', 'the failed first read');
  const failed = await textOf(page, '.detail-page');
  check(!failed.includes('Loading timeline') && failed.includes('not loaded yet') && !failed.includes('never'), `the failure still says loading: ${failed}`);
  check((await textOf(page, '#detail-inspector')).includes('Could not load the run details.'), 'the run details do not say that the read failed');
  check((await textOf(page, '.stale-submissions')).includes('Text that must stay in reach'), 'the saved text is out of reach');
  await until('the header keeps the name from the card', async () => (await textOf(page, '#detail-header .header-title')).startsWith('[7] Fix flaky test'));

  await page.goto(`${ORIGIN}/${detailHash('run-7', 'term')}`);
  await textUntil(page, '#term-pending', 'Could not load this agent.', 'Term after a failed read');
  check(!await exists(page, '#term-pending .spinner'), 'Term still says that it loads');
  await page.goto(`${ORIGIN}/${detailHash()}`);
  await textUntil(page, '#timeline', 'Could not load this conversation.', 'the Timeline again');

  const retry = page.locator('#banner-offline').getByRole('button', { name: 'Retry' });
  fx.fail.set('/api/history', { mode: 'hold', times: 1 });
  await retry.click();
  await until('Retry is on its way', () => fx.held.length === 1);
  check(await retry.getAttribute('aria-busy') === 'true' && await textOf(page, '#timeline') === 'Could not load this conversation.', 'Retry shows no progress');
  await answerHeld(fx, '/api/history');
  await until('the retry brings the prompt box back', () => page.locator('#composer-input').isEnabled());
  check(await valueOf(page, '#composer-input') === 'Text that must stay in reach' && !await exists(page, '.stale-submissions'), 'the draft was lost with the failure');
  check(fx.count('/api/agent/prompt') === 0, 'a draft was sent');
}

async function polishEmptyCenter(open) {
  const { page, fx } = await open({ viewport: { width: 1440, height: 900 } });
  const center = '#empty-center';
  fx.fail.set('/api/agents', { mode: 'hold', times: 1 });
  await openApp(page, '#/');
  await textUntil(page, center, 'Loading agents…', 'the center while the agents load');
  check(await page.locator('.list-main .loading').isVisible(), 'the list does not say that it loads');
  await desktopCheck(page, 'loading agents');
  fx.fail.set('/api/agents', { mode: 'reply', times: Infinity, status: 503, body: { error: { code: 'busy', message: 'Service is starting.' } } });
  fx.releaseHeld();
  await textUntil(page, center, 'Could not load the agents. Yinz keeps trying.', 'the center after a failure');
  check(!/Loading/.test(await textOf(page, '#app')), 'the page still says that it loads');
  check((await textOf(page, '#list-offline')).includes('not loaded yet'), 'the list banner names an age that does not exist');

  const retry = page.locator('#empty-center-retry');
  fx.fail.delete('/api/agents');
  fx.rows = [];
  await holdResponse(page, '/api/agents');
  await retry.focus();
  await page.keyboard.press('Enter');
  await waitForHeldResponse(page);
  check(await retry.getAttribute('aria-busy') === 'true', 'Retry now shows no progress');
  await releaseResponse(page);
  await textUntil(page, center, 'No agent is open. Choose + Start agent above to start one.', 'the center without agents');
  check(await page.getByRole('button', { name: 'Start agent' }).count() === 1, 'the center repeats a command');
  await page.click('#start-agent');
  await page.locator('#task-start').waitFor();
  await desktopCheck(page, 'Start beside an empty center');
  fx.rows = [row(fx, 'live:dev:8', 'busy')];
  await until('the first agent takes the center', () => exists(page, '#timeline .event'));
  check(!await exists(page, center), 'the empty center stayed');

  // Below the desktop tier the list alone says it.
  await page.setViewportSize({ width: 1000, height: 800 });
  fx.rows = [];
  await until('the split tier without agents', () => exists(page, '#list-empty'));
  check(!await exists(page, center), 'the split tier got a second message');
}

async function polishTaskProgress(open) {
  const { page, fx } = await open({ viewport: { width: 1440, height: 900 } });
  await openDetail(page);
  const task = page.locator('#task-start');
  const status = '#task-start .form-status';
  const submit = task.locator('button[type="submit"]');
  await holdResponse(page, '/api/agent/launch-choices');
  await page.click('#start-agent');
  await waitForHeldResponse(page);
  check((await loadingTexts(page, '#task-start')).join() === 'Loading choices…', 'the form does not say that its choices load');
  check(await task.getByLabel('Provider').locator('option').first().textContent() === 'Loading providers…', 'the provider list looks empty');
  await releaseResponse(page);
  await fillStart(task, 'new');
  await task.getByLabel('Branch name').fill('topic');
  await until('the form is complete', () => submit.isEnabled());
  const parts = ['#task-start button[type="submit"]', '#task-start .form-actions .button', '#task-start [name="branch"]'];
  const before = await rectsOf(page, parts);

  // Saved and locked before the request, as always: only what the form shows differs.
  fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
  await submit.dblclick();
  await until('the launch is on its way', () => fx.held.length === 1);
  await textUntil(page, status, 'Starting the agent… Creating the worktree can take a while.', 'the start says that it is starting');
  check(await submit.textContent() === 'Start agent' && await submit.getAttribute('aria-busy') === 'true' && await submit.isDisabled(),
    'Start agent does not show that it runs');
  check((await styleOf(page, parts[0], 'opacity'))[0] === '1', 'the running button is dimmed');
  check(await valueOf(page, '#task-start [name="branch"]') === 'topic' && await task.getByLabel('Branch name').isDisabled(), 'the sent fields left or can change');
  check(!/Check launch|Forget launch/.test(await task.textContent()), 'a start on its way looks like a failed one');
  sameRects(before, await rectsOf(page, parts), 'submitting Start');
  const saved = await page.evaluate((key) => sessionStorage.getItem(key), PENDING_LAUNCH);
  check(saved && JSON.parse(saved).body.checkout.branch === 'topic', 'the launch was not saved before it was sent');
  check(fx.count('/api/agent/launch') === 1, 'a double click sent two launches');

  // An unclear reply is what turns the form into the recovery.
  fx.releaseHeld();
  const checkLaunch = task.getByRole('button', { name: 'Check launch' });
  await checkLaunch.waitFor();
  await textUntil(page, '#task-start [role="alert"]', 'Cannot reach', 'the unclear launch');
  check(await textOf(page, status) === '', 'the status outlived the request');
  await task.getByRole('button', { name: 'Forget launch' }).waitFor();
  fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
  await checkLaunch.click();
  await textUntil(page, status, 'Checking the launch…', 'the check says what it does');
  check(await checkLaunch.getAttribute('aria-busy') === 'true' && await task.getByRole('button', { name: 'Forget launch' }).isDisabled(), 'the check shows no progress');
  fx.releaseHeld();
  await textUntil(page, '#task-start [role="alert"]', 'Cannot reach', 'the check failed too');
  const bodies = fx.bodies('/api/agent/launch');
  check(bodies.length === 2 && JSON.stringify(bodies[0]) === JSON.stringify(bodies[1]), 'the check was not the same launch');
  await forgetPendingLaunch(page);
  await task.getByRole('button', { name: 'Cancel' }).click();

  for (const { button, id, path, text, fill } of [
    { button: '#toolbar-move', id: 'task-move', path: '/api/agent/move', text: 'Moving the agent…',
      fill: async (form) => { await form.getByLabel('Group').selectOption('4'); await form.getByLabel('Tab', { exact: true }).selectOption('other'); } },
    { button: '#toolbar-close', id: 'task-close-agent', path: '/api/agent/close', text: 'Closing the agent…', fill: async () => {} },
  ]) {
    await page.click(button);
    const form = page.locator(`#${id}`);
    await form.waitFor();
    await fill(form);
    const press = form.locator('button[type="submit"]');
    await until('the form is complete', () => press.isEnabled());
    const label = await press.textContent();
    const at = await rectsOf(page, [`#${id} button[type="submit"]`]);
    fx.fail.set(path, { mode: 'hold', times: 1 });
    await press.click();
    await textUntil(page, `#${id} .form-status`, text, text);
    check(await press.textContent() === label && await press.getAttribute('aria-busy') === 'true', `${label} shows no progress`);
    sameRects(at, await rectsOf(page, Object.keys(at)), label);
    await until('the request is on its way', () => fx.held.length === 1);
    fx.releaseHeld();
    await form.getByRole('alert').waitFor();
    check(fx.count(path) === 1 && await textOf(page, `#${id} .form-status`) === '', `${label} was sent again`);
    await form.getByRole('button', { name: 'Cancel' }).click();
  }

  // The phone sheet says it beside its buttons, which stay where the thumb is.
  const phone = await open();
  await openList(phone.page);
  await phone.page.click('#start-agent');
  await fillStart(phone.page.locator('#sheet-start'));
  const press = phone.page.locator('#sheet-start button[type="submit"]');
  await until('the phone form is complete', () => press.isEnabled());
  const sheet = ['#sheet-start', '#sheet-start button[type="submit"]', '#sheet-start .form-actions .button'];
  const sheetBefore = await rectsOf(phone.page, sheet);
  phone.fx.fail.set('/api/agent/launch', { mode: 'hold', times: 1 });
  await press.click();
  await textUntil(phone.page, '#sheet-start .form-status', 'Starting the agent…', 'the phone start');
  sameRects(sheetBefore, await rectsOf(phone.page, sheet), 'submitting Start on a phone');
  await noHorizontalOverflow(phone.page, 'a phone start');
}

async function polishInterrupt(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await openDetail(page);
  const button = page.locator('#toolbar-interrupt');
  const box = await rectsOf(page, ['#toolbar-keys', '#toolbar-move', '#tab-timeline']);
  const confirm = async () => {
    await button.click();
    await page.locator('#toolbar-interrupt-confirm').click();
  };
  fx.fail.set('/api/agent/keys', { mode: 'hold', times: 1 });
  await confirm();
  await until('Esc is on its way', () => fx.held.length === 1);
  await until('Interrupt says so', async () => await button.textContent() === 'Sending…');
  check(await button.getAttribute('aria-busy') === 'true' && await button.getAttribute('aria-disabled') === 'true', 'Interrupt shows no progress');
  check(await activeId(page) === 'toolbar-interrupt', 'the focus left Interrupt');
  check((await styleOf(page, '#toolbar-interrupt', 'opacity'))[0] === '1', 'the running Interrupt is dimmed');
  sameRects(box, await rectsOf(page, Object.keys(box)), 'sending Esc');
  await page.keyboard.press('Enter');
  await page.keyboard.press('Space');
  const spot = await button.boundingBox();
  await page.mouse.dblclick(spot.x + spot.width / 2, spot.y + spot.height / 2);
  await page.keyboard.press('Escape');
  check(!await exists(page, '#toolbar-interrupt-confirm') && fx.count('/api/agent/keys') === 1, 'Interrupt was armed again while Esc was on its way');
  await answerHeld(fx, '/api/agent/keys');
  await until('Interrupt is ready again', async () => await button.textContent() === 'Interrupt' && !await button.getAttribute('aria-busy'));
  await confirm();
  await until('a new confirmation sends a new Esc', () => fx.count('/api/agent/keys') === 2);
  await until('Interrupt settles', async () => !await button.getAttribute('aria-disabled'));

  // A lost reply frees it too, and sends nothing by itself.
  fx.fail.set('/api/agent/keys', { mode: 'abort', times: 1 });
  await confirm();
  await until('the lost Esc', () => fx.count('/api/agent/keys') === 3);
  await until('Interrupt is ready after a lost reply', async () => await button.textContent() === 'Interrupt' && !await button.getAttribute('aria-disabled'));
  await idle(page);
  check(fx.count('/api/agent/keys') === 3, 'a lost Esc was sent again');
}

async function polishSteadyControls(open) {
  for (const width of [1100, 1440]) {
    const { page, fx, context } = await open({ viewport: { width, height: 900 } });
    const rows = [row(fx, 'live:dev:8', 'busy'), row(fx, 'live:dev:11', 'waiting', { title: 'The next one' })];
    fx.rows = rows;
    await openDetail(page, detailHash('run-8', 'timeline', 'live:dev:8'));
    await textUntil(page, '#workbench-connection', 'updated', 'the first read');
    const commands = ['#list-refresh', '#list-next-waiting', '#start-agent'];
    const before = await rectsOf(page, commands);
    const hash = await hashOf(page);
    await holdResponse(page, '/api/agents');
    // The second click of a double click used to land on Next.
    const point = await page.locator('#list-refresh').boundingBox();
    await page.mouse.click(point.x + point.width - 2, point.y + point.height / 2);
    await textUntil(page, '#workbench-connection', 'Refreshing…', 'the refresh says so');
    sameRects(before, await rectsOf(page, commands), `refreshing at ${width}px`);
    check(await page.getAttribute('#list-refresh', 'aria-busy') === 'true', 'Refresh shows no progress');
    await page.mouse.click(point.x + point.width - 2, point.y + point.height / 2);
    check(await hashOf(page) === hash, 'the second press on Refresh opened another agent');
    await waitForHeldResponse(page);
    await releaseResponse(page);
    await textUntil(page, '#workbench-connection', 'updated', 'the finished refresh');
    await until('Refresh settles', async () => !await page.getAttribute('#list-refresh', 'aria-busy'));
    sameRects(before, await rectsOf(page, commands), `refreshed at ${width}px`);
    await context.close();
  }

  const { page, fx } = await open({ viewport: { width: 1440, height: 900 } });
  await openDetail(page);
  const around = ['#toolbar-focus', '#toolbar-interrupt', '#toolbar-move', '#toolbar-dupe', '#toolbar-close', '#tab-timeline', '#tab-split', '.detail-body'];
  const idleRects = await rectsOf(page, around);
  fx.fail.set('/api/agent/dupe', { mode: 'hold', times: 1 });
  await page.click('#toolbar-dupe');
  await until('the duplicate is on its way', () => fx.held.length === 1);
  await textUntil(page, '.action-bar [role="status"]', 'Starting a duplicate…', 'the duplicate says so');
  check(await page.getAttribute('#toolbar-dupe', 'aria-busy') === 'true' && (await styleOf(page, '#toolbar-dupe', 'opacity'))[0] === '1', 'Dupe shows no progress');
  sameRects(idleRects, await rectsOf(page, around), 'starting a duplicate');
  fx.fail.set('/api/agent/dupe', launchReplyOnce(409, 'launch_rejected', 'No'));
  fx.releaseHeld();
  await page.locator('.action-bar [role="alert"]').waitFor();
  await forgetPendingLaunch(page);
  await page.reload();
  await page.locator('#toolbar-fork').click();
  const chip = page.locator('.action-chip').first();
  await chip.waitFor();
  const strip = [...around, '#toolbar-fork', '#toolbar-fork-choice-0', '#toolbar-fork-choice-1', '#toolbar-fork-cancel'];
  const forkRects = await rectsOf(page, strip);
  fx.fail.set('/api/agent/fork', { mode: 'hold', times: 1 });
  await chip.click();
  await until('the fork is on its way', () => fx.held.length === 1);
  check((await page.locator('.action-chip').evaluateAll((all) => all.map((el) => el.getAttribute('aria-busy')))).join() === 'true,',
    'the pressed provider is not the one that shows progress');
  sameRects(forkRects, await rectsOf(page, strip), 'starting a fork');
  fx.releaseHeld();
  await page.locator('.action-bar [role="alert"]').waitFor();
  await forgetPendingLaunch(page);

  // The answer's progress follows its buttons.
  fx.live = { run: 'run-7', ref: { ...REF7, kind: 'claude' }, state: 'waiting', pending_permission: permissionPrompt('one', '{"command":"ls"}') };
  await fixturePoll(page, fx);
  const allow = page.locator('.permission-card').getByRole('button', { name: 'Allow once' });
  await allow.waitFor();
  // Playwright scrolls the page while it waits for a button that still ignores clicks.
  await until('the request is ready', async () => await allow.getAttribute('aria-disabled') === null);
  await idle(page);
  const card = ['.permission-card', '.permission-card .button'];
  const cardRects = await rectsOf(page, card);
  const allowBox = await allow.boundingBox();
  await holdResponse(page, '/api/agent/question/answer');
  await allow.click();
  await waitForHeldResponse(page);
  await textUntil(page, '.permission-card [role="status"]', 'Submitting…', 'the decision is on its way');
  sameRects(cardRects, await rectsOf(page, card), 'submitting a decision');
  const allowNow = await allow.boundingBox();
  check(Math.abs(allowNow.x - allowBox.x) < 1 && Math.abs(allowNow.y - allowBox.y) < 1, 'the pressed answer moved');
  await releaseResponse(page);
  await until('the decision is submitted', () => fx.count('/api/agent/question/answer') === 1);
}

async function polishLoadingTexts(open) {
  const { page, fx } = await open({ viewport: { width: 1440, height: 900 } });
  await openDetail(page);
  const inspector = '#detail-inspector';
  const loadsAs = async (pathname, press, scope, text) => {
    await idle(page);
    await holdResponse(page, pathname);
    await press();
    await waitForHeldResponse(page);
    check((await loadingTexts(page, scope)).join() === text, `${pathname} loads as ${JSON.stringify(await loadingTexts(page, scope))}, not ${text}`);
    await releaseResponse(page);
    await until(`${text} ends`, async () => !(await loadingTexts(page, scope)).length);
  };
  await loadsAs('/api/event', () => page.locator('.event-read').first().click(), inspector, 'Loading message…');
  await loadsAs('/api/tools', () => page.locator('.tools-group').first().click(), inspector, 'Loading tool records…');
  // Later pages show progress in the pressed button, which keeps its place in the tab order.
  const more = page.locator('#reader-more');
  await holdResponse(page, '/api/tools');
  await more.focus();
  await page.keyboard.press('Enter');
  await waitForHeldResponse(page);
  await page.keyboard.press('Enter');
  check(await more.getAttribute('aria-busy') === 'true' && await more.textContent() === 'Load older records' && await activeId(page) === 'reader-more',
    'loading older records changed or lost its button');
  await releaseResponse(page);
  await textUntil(page, inspector, 'older tool record', 'the older records');
  check(fx.count('/api/tools') === 2, 'a second press asked again');

  await loadsAs('/api/prompts', () => page.click('#inspector-tab-prompts'), inspector, 'Loading past prompts…');
  await page.click('#inspector-tab-info');
  await loadsAs('/api/agent/launch-choices', () => page.click('#toolbar-fork'), '.action-bar', 'Loading providers…');
  await page.click('#toolbar-fork-cancel');
  await loadsAs('/api/agent/destinations', () => page.click('#toolbar-move'), '#task-move', 'Loading choices…');
  await page.locator('#task-move').getByRole('button', { name: 'Cancel' }).click();

  await page.evaluate(() => { document.getElementById('timeline').scrollTop = 0; });
  const earlier = page.locator('#timeline-earlier');
  await earlier.waitFor();
  await holdResponse(page, '/api/history');
  await earlier.click();
  await waitForHeldResponse(page);
  check(await earlier.getAttribute('aria-busy') === 'true' && await earlier.textContent() === 'Load earlier', 'Load earlier changed its label');
  await releaseResponse(page);
  await until('earlier messages', () => exists(page, '#timeline [data-key="e1"]'));

  // Waiting for a working agent is not the amber that asks for the person.
  fx.live.state = 'busy';
  await fixturePoll(page, fx);
  await textUntil(page, '.timeline-response[role="status"]', 'Waiting for agent…', 'the waiting line');
  check((await styleOf(page, '.timeline-response', 'color'))[0] !== WAITING, 'a working agent has the attention color');
}

/** Every text that the message at the bottom of the page shows from now on, in order. */
async function recordToasts(page) {
  const texts = [];
  await page.exposeFunction('__yinzToast', (text) => { texts.push(text); });
  await page.evaluate(() => new MutationObserver(() => {
    const { textContent } = document.getElementById('toast');
    if (textContent) window.__yinzToast(textContent);
  }).observe(document.getElementById('toast'), { childList: true, subtree: true, characterData: true }));
  return texts;
}

/** Open an agent from its card and wait for its own prompt box. */
async function openFromCard(page, agent) {
  await cardLink(page, agent.id).click();
  await until(`the prompt box of ${agent.id}`, async () => await exists(page, '#composer-input:not(:disabled)')
    && await page.getAttribute('#composer-input', 'placeholder') === `Message [${agent.pane}] · Enter sends`);
}

/** Send a prompt to `agent` and open `next` before the reply arrives. */
async function sendAndLeave(page, agent, next, text) {
  await openFromCard(page, agent);
  await page.locator('#composer-input').fill(text);
  await holdResponse(page, '/api/agent/prompt');
  await page.keyboard.press('Enter');
  await waitForHeldResponse(page);
  await openFromCard(page, next);
}

/** Whether a card shows a badge and its link's accessible name has the same words. */
async function cardMarked(page, id, badge) {
  const badges = await page.locator(`${cardSelector(id)} .card-main > .badges > .badge`).evaluateAll((nodes) =>
    nodes.map((node) => node.textContent.replace(/[^\w\s]/g, '').trim()));
  const named = (await cardLink(page, id).getAttribute('aria-label')).split(', ').includes(badge);
  check(badges.includes(badge) === named, `card ${id} shows ${badges} but is named ${await cardLink(page, id).getAttribute('aria-label')}`);
  return named;
}

async function desktopPolishUndelivered(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const home = { tab_group: { id: 0, name: 'Home' } };
  const first = row(fx, AGENT_ID, 'idle', { ...home, title: `Fix flaky test ${XSS(1)}` });
  const second = row(fx, 'live:dev:8', 'busy', home);
  fx.rows = [first, second];
  await openList(page);
  fx.prompt = 'rejected';
  await sendAndLeave(page, first, second, 'Please rebase on main');
  check(!await cardMarked(page, first.id, 'Draft') && !await cardMarked(page, first.id, 'Not sent'), 'a prompt on its way was marked');
  await releaseResponse(page);
  await textUntil(page, '#toast', `[7] Fix flaky test ${XSS(1)}: not sent. Refused ${XSS(5)}`, 'the refusal names the agent');
  check(await page.locator('#toast.toast-error').count() === 1, 'the refusal looks like a success');
  await until('the card says Not sent', () => cardMarked(page, first.id, 'Not sent'));
  check(!await exists(page, '#submission-failed'), 'the refusal appeared on another agent');
  await noInjection(page);
  await page.reload();
  await until('the mark survives a reload', async () => await exists(page, cardSelector(first.id))
    && await cardMarked(page, first.id, 'Not sent'), NAVIGATION_TIMEOUT);
  check(fx.count('/api/agent/prompt') === 1, 'the refused prompt was sent again');

  // Its own page shows the reason and clears the mark.
  await openFromCard(page, first);
  await textUntil(page, '#submission-failed', 'Refused', 'the reason on its own page');
  await page.locator('#submission-failed').getByRole('button', { name: 'Dismiss' }).click();
  await until('Dismiss clears the mark', async () => !await cardMarked(page, first.id, 'Not sent'));

  // A lost reply leaves the outcome open, and a card in another group says so too.
  const waiting = row(fx, first.id, 'waiting', { ...home, title: 'Fix flaky test' });
  const elsewhere = row(fx, 'live:dev:20', 'idle', { tab_group: { id: 1, name: 'Elsewhere' } });
  fx.rows = [waiting, second, elsewhere];
  await refreshFixture(page, fx, '/api/agents');
  await page.locator('#composer-input').fill('Is this delivered?');
  fx.fail.set('/api/agent/prompt', { mode: 'hold', times: 1 });
  await page.keyboard.press('Enter');
  await until('the prompt is on its way', () => fx.held.length === 1);
  await switchGroup(page, 'browser-check', 1);
  fx.releaseHeld();
  await textUntil(page, '#toast', '[7] Fix flaky test: Outcome unknown', 'the lost reply names the agent');
  const link = page.locator('a.waiting-row');
  await until('the waiting row says Check message', async () => (await textOf(page, 'a.waiting-row .badge') ?? '') === 'Check message'
    && (await link.getAttribute('aria-label')).split(', ').includes('Check message'));
  for (const width of [1100, 1280, 1440, 1920]) {
    await page.setViewportSize({ width, height: 800 });
    await nextFrame(page);
    await desktopCheck(page, `a marked waiting row at ${width}px`);
    check(await link.locator('.waiting-row-title').evaluate((node) => node.clientWidth >= 60), `the badge squeezed out the agent's name at ${width}px`);
  }
  check(fx.count('/api/agent/prompt') === 2, 'an uncertain prompt was sent again');
}

async function desktopPolishOutcomeMessages(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const first = row(fx, AGENT_ID, 'busy');
  const second = row(fx, 'live:dev:8', 'busy');
  fx.rows = [first, second];
  await openList(page);
  const toasts = await recordToasts(page);
  const steered = 'Sent. The agent will pick it up at its next opportunity.';
  fx.prompt = 'steered';
  await sendAndLeave(page, first, second, 'When you get to it');
  await releaseResponse(page);
  await textUntil(page, '#toast', `[7] Agent 7: ${steered}`, 'a message for another agent names it');
  await until('the reply settled', () => idle(page));
  check(JSON.stringify([...new Set(toasts)]) === JSON.stringify([`[7] Agent 7: ${steered}`]), `messages: ${toasts}`);

  // The agent on screen needs no name, and its own page shows a failure.
  await page.click('#tab-term');
  toasts.length = 0;
  await page.locator('#composer-input').fill('For the agent on screen');
  await page.keyboard.press('Enter');
  await textUntil(page, '#toast', /^Sent\. /, 'a message for the agent on screen');
  fx.prompt = 'rejected';
  await page.locator('#composer-input').fill('Refused on screen');
  await page.keyboard.press('Enter');
  await textUntil(page, '#submission-failed', 'Refused', 'the refusal beside the prompt box');
  await nextFrame(page);
  check(JSON.stringify([...new Set(toasts)]) === JSON.stringify([steered]), `messages for the agent on screen: ${toasts}`);
  await page.locator('#submission-failed').getByRole('button', { name: 'Dismiss' }).click();

  // A prompt that meets a replaced agent, told on a page without a prompt box for it.
  toasts.length = 0;
  fx.rows = [{ ...first, title: `Agent ${'x'.repeat(100)}` }, second];
  fx.fail.set('/api/agent/prompt', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'target_changed', message: 'Changed' } } });
  await refreshFixture(page, fx, '/api/agents');
  await sendAndLeave(page, first, second, 'For the earlier conversation');
  fx.rows = [{ ...first, ref: { ...first.ref, session_id: 'conv-2' } }, second];
  await releaseResponse(page);
  await textUntil(page, '#toast', `[7] Agent ${'x'.repeat(53)}…: not sent. The agent changed or disappeared.`, 'a replaced agent with a long title');
  await refreshFixture(page, fx, '/api/agents');
  await until('the mark stays with the pane that replaced it', () => cardMarked(page, first.id, 'Not sent'));

  // An ended sign-in explains itself on the sign-in page.
  toasts.length = 0;
  fx.fail.set('/api/agent/prompt', { mode: 'reply', times: 1, status: 401, body: { error: { code: 'unauthenticated' } } });
  await sendAndLeave(page, second, first, 'Sent as the sign-in ends');
  await page.evaluate(() => { window.__yinzReleaseResponse(); });
  await until('the sign-in page', () => pathOf(page) === '/login', NAVIGATION_TIMEOUT);
  check(!toasts.length, `messages on the way to the sign-in page: ${toasts}`);
}

async function desktopPolishDrafts(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const rows = [AGENT_ID, 'live:dev:8', 'live:dev:9'].map((id) => row(fx, id, 'waiting'));
  const [first, second, third] = rows;
  fx.rows = rows;
  await openList(page);
  await openFromCard(page, second);
  await page.click('#composer-input');
  await page.keyboard.type('A half-written thought');
  await nextFrame(page);
  check(!await cardMarked(page, second.id, 'Draft'), 'the open agent is marked while its draft is in view');
  const tops = () => page.locator('.agent-card .quick-keys').evaluateAll((keys) => keys.map((node) => Math.round(node.getBoundingClientRect().top)));
  const before = await tops();
  await openFromCard(page, first);
  await until('the draft left behind is marked', () => cardMarked(page, second.id, 'Draft'));
  check(JSON.stringify(await tops()) === JSON.stringify(before), 'the badge moved the quick keys');
  check(!await cardMarked(page, first.id, 'Draft') && !await cardMarked(page, third.id, 'Draft'), 'an agent without a draft is marked');
  await page.reload();
  await until('the mark survives a reload', async () => await exists(page, cardSelector(second.id))
    && await cardMarked(page, second.id, 'Draft'), NAVIGATION_TIMEOUT);
  await openFromCard(page, second);
  check(await valueOf(page, '#composer-input') === 'A half-written thought', 'the draft was lost');
  check(!await cardMarked(page, second.id, 'Draft'), 'opening the agent kept its mark');
  await page.locator('#composer-input').fill('  \n');
  await openFromCard(page, first);
  check(!await cardMarked(page, second.id, 'Draft'), 'a blank draft was marked');
  check(fx.count('/api/agent/prompt') === 0, 'a draft was sent');
}

async function desktopPolishFinished(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const home = { tab_group: { id: 0, name: 'Home' } };
  const other = { tab_group: { id: 1, name: 'Other agents that review the parser' } };
  const busy = (n, group) => row(fx, `live:dev:${n}`, 'busy', group);
  const idleNow = (agent) => ({ ...agent, state: 'idle', status: 'idle' });
  const [open7, near, interrupted, far, resting] = [busy(7, home), busy(8, home), busy(9, home), busy(21, other), row(fx, 'live:dev:20', 'idle', other)];
  // The group page previews its first agent, which counts as looking at it.
  fx.rows = [open7, near, interrupted, resting, far];
  await openList(page);
  await openFromCard(page, open7);
  const group = async (id) => (await textOf(page, `#tab-groups-panel a[href="${groupRoute('browser-check', id)}"]`)).replace(/\s+/g, ' ');
  const finished = (id) => cardMarked(page, id, 'Finished');
  check(!(await group(0)).includes('finished') && !(await group(1)).includes('finished'), 'the first list marked an agent');
  await page.mouse.move(700, 400);
  const title = await page.title();
  const links = () => page.locator('#tab-groups-panel .group-link').evaluateAll((all) => all.map((el) => el.getBoundingClientRect().height).join());
  const heights = await links();

  fx.rows = [idleNow(open7), idleNow(near), interrupted, resting, idleNow(far)];
  await refreshFixture(page, fx, '/api/agents');
  await until('an agent beside the open one finished', () => finished(near.id));
  await until('the finished agent comes first', async () => (await shownCards(page))[0] === near.id);
  check(!await finished(open7.id) && await cardMarked(page, open7.id, 'Idle'), 'the open agent was marked as finished elsewhere');
  check(!await cardMarked(page, near.id, 'Idle'), 'a finished agent also says Idle');
  check((await group(0)).includes('✓ 1, 1 finished') && (await group(1)).includes('✓ 1, 1 finished'), `group links: ${await group(0)} | ${await group(1)}`);
  check(await links() === heights, `a mark changed the height of a group: ${heights} to ${await links()}`);
  check(await page.title() === title, 'a finished agent changed the attention count');
  const colors = await page.locator('.state-finished').evaluate((node) => [getComputedStyle(node).color, getComputedStyle(document.documentElement).getPropertyValue('--waiting')]);
  check(colors[0] !== 'rgb(251, 191, 36)', `finished looks like needs you: ${colors}`);
  for (const width of [1100, 1440, 1920]) {
    await page.setViewportSize({ width, height: 800 });
    await nextFrame(page);
    await desktopCheck(page, `finished agents at ${width}px`);
  }
  await page.setViewportSize({ width: 1280, height: 800 });

  // The marks last until the agent is opened, or works again.
  await refreshFixture(page, fx, '/api/agents');
  check(await finished(near.id), 'the next list cleared the mark');
  await openFromCard(page, near);
  await until('opening the agent clears its mark', async () => !await finished(near.id) && !(await group(0)).includes('finished'));
  const recent = { ...busy(22, other), last_prompt_at_ms: 1000 };
  fx.rows = [idleNow(open7), idleNow(near), interrupted, resting, far, recent];
  await refreshFixture(page, fx, '/api/agents');
  await until('an agent that works again is not finished', async () => !(await group(1)).includes('finished'));

  // An agent stopped from this page has not finished, even once another is open.
  await openFromCard(page, interrupted);
  await page.click('#toolbar-interrupt');
  await page.click('#toolbar-interrupt-confirm');
  await until('Esc was sent', () => fx.count('/api/agent/keys') === 1);
  await openFromCard(page, near);
  fx.rows = [idleNow(open7), idleNow(near), idleNow(interrupted), resting, idleNow(far), idleNow(recent)];
  await refreshFixture(page, fx, '/api/agents');
  await until('both other agents finished', async () => (await group(1)).includes('✓ 2, 2 finished'));
  check(!await finished(interrupted.id) && !(await group(0)).includes('finished'), 'an interrupted agent was marked as finished');

  // Below 1100 px the cards stay as they were, and a reload marks nothing.
  await switchGroup(page, 'browser-check', 1);
  // The first card is previewed automatically, clearing just the newer finish.
  await until('the newer finished agent opens first', async () =>
    await cardLink(page, recent.id).getAttribute('aria-current') === 'page' && !await finished(recent.id));
  await openFromCard(page, resting);
  check(await finished(far.id), 'the mark did not survive a group change');
  await page.setViewportSize({ width: 1024, height: 800 });
  await until('no mark at 1024px', () => cardMarked(page, far.id, 'Idle'));
  await page.setViewportSize({ width: 1280, height: 800 });
  await until('the mark is back at 1280px', () => finished(far.id));
  await page.reload();
  await until('the reloaded list', () => exists(page, cardSelector(far.id)), NAVIGATION_TIMEOUT);
  check(!await finished(far.id), 'a reload marked an agent as finished');
}

async function desktopPolishLaunchWhileTyping(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const own = row(fx, 'live:dev:8', 'busy');
  fx.rows = [own];
  await openList(page);
  await openFromCard(page, own);
  const box = page.locator('#composer-input');
  const banner = page.locator('.banner');
  const here = hashOf(page);
  await page.click('#start-agent');
  const form = page.locator('#detail-inspector');
  await fillStart(form);
  // The start itself can take a while, and its answer does not take the focus.
  await holdResponse(page, '/api/agent/launch');
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await waitForHeldResponse(page);
  await box.click();
  await page.keyboard.type('Please also ');
  await releaseResponse(page);
  await textUntil(page, '.banner', 'Waiting for codex', 'the launch wait');
  check(await activeId(page) === 'composer-input', 'the start took the focus from the prompt box');
  await page.keyboard.type('check the ');
  const started = row(fx, AGENT_ID, 'idle', { title: 'New agent' });
  fx.rows = [own, started];
  await page.keyboard.type('socket backlog ');
  await textUntil(page, '.banner', `The new codex agent in ${started.pane_id} is ready.`, 'the banner while typing');
  await page.keyboard.type('retry');
  check(await valueOf(page, '#composer-input') === 'Please also check the socket backlog retry' && hashOf(page) === here
    && await activeId(page) === 'composer-input', `the new agent interrupted the typing at ${hashOf(page)}`);
  check(await savedPendingLaunch(page) === null, 'a verified launch kept its receipt');
  await until('another agent can be started', () => page.locator('#start-agent').isEnabled());
  // A later list does not end the offer.
  await refreshFixture(page, fx, '/api/agents');
  await banner.getByRole('button', { name: 'Dismiss' }).click();
  await until('Dismiss ends the offer', async () => await banner.count() === 0);
  await page.keyboard.type('.');
  check(await valueOf(page, '#composer-input') === 'Please also check the socket backlog retry.' && hashOf(page) === here,
    'Dismiss took the focus from the prompt box');

  // Dupe waits too, and Open goes to the run the agent has by then.
  const child = row(fx, 'live:dev:9', 'idle', { pane_id: 'terminal_9', run: null });
  await page.click('#toolbar-dupe');
  await textUntil(page, '.banners', 'Waiting for codex', 'the Dupe wait');
  await box.click();
  await page.keyboard.press('End');
  fx.rows = [own, child];
  await page.keyboard.type(' Then stop');
  await textUntil(page, '.banners', 'The new codex agent in terminal_9 is ready.', 'the Dupe banner while typing');
  fx.rows = [own, { ...child, run: 'run-9' }];
  await refreshFixture(page, fx, '/api/agents');
  await banner.getByRole('button', { name: 'Open' }).click();
  await until('Open shows the new agent and its prompt box', async () =>
    hashOf(page).startsWith(`#/a/${encodeURIComponent(child.id)}?run=run-9`) && await activeId(page) === 'composer-input'
    && await page.getAttribute('#composer-input', 'placeholder') === 'Message [9] · Enter sends');
  check(await valueOf(page, '#composer-input') === '', 'the draft followed to the new agent');
  await page.goBack();
  await until('the draft stayed with its agent', async () => hashOf(page) === here
    && await valueOf(page, '#composer-input') === 'Please also check the socket backlog retry. Then stop');

  // Typing in the terminal counts, and a keyboard Dismiss keeps a place on the page.
  await page.click('#tab-term');
  await textUntil(page, '.xterm-rows', SCREEN_LAST, 'the terminal');
  fx.rows = [own]; // The fixture gives every duplicate the same pane.
  await refreshFixture(page, fx, '/api/agents');
  await page.click('#toolbar-dupe');
  await textUntil(page, '.banners', 'Waiting for codex', 'the second Dupe wait');
  await page.locator('.xterm-helper-textarea').focus();
  const inTerm = hashOf(page);
  fx.rows = [own, row(fx, 'live:dev:10', 'idle', { pane_id: 'terminal_9' })];
  await textUntil(page, '.banners', 'The new codex agent in terminal_9 is ready.', 'the banner beside the terminal');
  check(hashOf(page) === inTerm && await isFocused(page.locator('.xterm-helper-textarea')), 'the new agent took the terminal away');
  await banner.getByRole('button', { name: 'Dismiss' }).focus();
  await page.keyboard.press('Enter');
  await until('a keyboard Dismiss keeps the focus on the page', () => isFocused(page.locator('.detail-page')));
  check(fx.count('/api/agent/prompt') === 0, 'a launch sent a prompt');

  // The banner is at the top of the list. Scrolled away from it, a message tells instead.
  const many = await open({ viewport: { width: 1280, height: 800 } });
  const rows = Array.from({ length: 15 }, (_, i) => row(many.fx, `live:dev:${20 + i}`, 'busy'));
  many.fx.rows = rows;
  await openList(many.page);
  await openFromCard(many.page, rows[0]);
  const pane = many.page.locator('.list-main').locator('..');
  await pane.evaluate((el) => { el.scrollTop = 900; });
  check(await pane.evaluate((el) => el.scrollTop) > 300, 'the list does not scroll');
  // What the reader sees keeps its place. The banner above it changes scrollTop.
  const inView = await many.page.locator('.agent-card').evaluateAll((cards) => cards.find((card) => card.getBoundingClientRect().top > 300).dataset.agentId);
  const place = async () => (await many.page.locator(cardSelector(inView)).boundingBox()).y;
  const still = await place();
  await many.page.click('#start-agent');
  await fillStart(many.page.locator('#detail-inspector'));
  await holdResponse(many.page, '/api/agent/launch');
  await many.page.locator('#detail-inspector').getByRole('button', { name: 'Start agent', exact: true }).click();
  await waitForHeldResponse(many.page);
  await many.page.click('#composer-input');
  await releaseResponse(many.page);
  await textUntil(many.page, '#toast', 'Waiting for codex', 'the wait outside the view');
  await many.page.keyboard.type('Going on');
  many.fx.rows = [...rows, row(many.fx, AGENT_ID, 'idle', { title: 'New agent' })];
  await textUntil(many.page, '#toast', 'is ready. Open it at the top of the Agents list.', 'the ready agent outside the view');
  check(await activeId(many.page) === 'composer-input' && await valueOf(many.page, '#composer-input') === 'Going on'
    && Math.abs(await place() - still) <= 1, `the message took the focus from the prompt box or moved the list: ${still} -> ${await place()}`);
  await pane.evaluate((el) => { el.scrollTop = 0; });
  await many.page.locator('.banner').getByRole('button', { name: 'Open' }).click();
  await until('Open at the top of the list', () => hashOf(many.page).startsWith(`#/a/${encodeURIComponent(AGENT_ID)}`));
}

async function desktopPolishLaunchFocus(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const own = row(fx, 'live:dev:8', 'busy');
  fx.rows = [own];
  await openList(page);
  await page.click('#start-agent');
  const form = page.locator('#detail-inspector');
  await fillStart(form);
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await textUntil(page, '.banner', 'Waiting for codex', 'the launch wait');
  const started = row(fx, AGENT_ID, 'idle');
  fx.rows = [own, started];
  const arrives = (id) => until(`${id} opens`, () => decodeURIComponent(hashOf(page)).startsWith(`#/a/${id}?`));
  await arrives(AGENT_ID);
  await until('the new agent is ready for its first prompt', async () => await activeId(page) === 'composer-input');

  // The prompt box can open later than the page. A press in between ends the offer.
  const dupe = async (n) => {
    fx.rows = [started]; // The fixture gives every duplicate the same pane.
    await refreshFixture(page, fx, '/api/agents');
    await page.focus('#toolbar-dupe');
    await page.keyboard.press('Enter');
    await textUntil(page, '.banners', 'Waiting for codex', 'the Dupe wait');
    fx.rows = [started, row(fx, `live:dev:${n}`, 'idle', { pane_id: 'terminal_9' })];
    await arrives(`live:dev:${n}`);
  };
  const usable = (can_prompt) => { fx.live = { can_prompt, prompt_unavailable: can_prompt ? null : 'Starting up.' }; };
  usable(false);
  await dupe(9);
  await textUntil(page, '#composer-reason', 'Starting up.', 'a prompt box that is not ready');
  check(await page.evaluate(() => document.activeElement === document.body), 'the focus went somewhere else first');
  usable(true);
  await until('the prompt box takes the focus once it is ready', async () => await activeId(page) === 'composer-input');
  usable(false);
  await dupe(10);
  await textUntil(page, '#composer-reason', 'Starting up.', 'the next prompt box that is not ready');
  await page.keyboard.press('ArrowDown');
  usable(true);
  await until('the prompt box is ready', () => exists(page, '#composer-input:not(:disabled)'));
  await nextFrame(page);
  check(await activeId(page) !== 'composer-input', 'the prompt box took the focus after a key press');

  // The run is recorded a little later, which starts the page again, but not under the typing.
  const early = row(fx, 'live:dev:12', 'idle', { pane_id: 'terminal_9', run: null });
  fx.rows = [started];
  await refreshFixture(page, fx, '/api/agents');
  await page.click('#toolbar-dupe');
  await textUntil(page, '.banners', 'Waiting for codex', 'the Dupe wait before a run');
  fx.rows = [started, early];
  await until('the agent opens without a run', async () => decodeURIComponent(hashOf(page)).startsWith(`#/a/${early.id}`) && await activeId(page) === 'composer-input');
  const prompt = 'Do not delete the sources of the parser, only write a plan';
  const typing = page.keyboard.type(prompt, { delay: 60 });
  fx.rows = [started, { ...early, run: 'run-12' }];
  await refreshFixture(page, fx, '/api/agents');
  await typing;
  check(await valueOf(page, '#composer-input') === prompt, `the first prompt became ${await valueOf(page, '#composer-input')}`);
  await until('the page of the recorded run', () => hashOf(page).includes('run=run-12'));
  await until('the prompt box has the focus again', async () => await activeId(page) === 'composer-input');
  await page.keyboard.type(' first');
  await page.keyboard.press('Enter');
  await until('the first prompt is sent', () => sentTexts(fx).length === 1);
  check(sentTexts(fx)[0] === `${prompt} first`, `sent ${JSON.stringify(sentTexts(fx))}`);

  // Narrower screens may show a keyboard on focus, so they stay as they were.
  await page.setViewportSize({ width: 1024, height: 800 });
  await dupe(11);
  await until('the prompt box at 1024px', () => exists(page, '#composer-input:not(:disabled)'));
  await nextFrame(page);
  check(await activeId(page) !== 'composer-input', 'the prompt box took the focus at 1024px');
}

async function desktopPolishDoublePress(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const agent = row(fx, AGENT_ID, 'waiting');
  fx.rows = [agent];
  await openList(page);
  const toasts = await recordToasts(page);
  const keys = () => fx.bodies('/api/agent/keys').map((body) => body.keys.join('+')).join();
  const key = page.locator(`${cardSelector(agent.id)} .quick-key[data-key="1"]`);
  const press = async (locator, clickCount) => {
    const { x, y, width, height } = await locator.boundingBox();
    await page.mouse.move(x + width / 2, y + height / 2);
    await page.mouse.down({ clickCount });
    await page.mouse.up({ clickCount });
  };
  await press(key, 1);
  await until('the first press answers', () => keys() === '1');
  // The reply is back and the agent asks its next question before the second press lands.
  await until('the key is ready again', () => key.isEnabled());
  await idle(page);
  await press(key, 2);
  await idle(page);
  await nextFrame(page);
  check(keys() === '1', `a double-click sent ${keys()}`);
  check(!toasts.some((text) => text.includes('No key was sent')), 'the second press of a double-click was reported');
  // Another key, a later press and the keyboard are answers of their own.
  await press(page.locator(`${cardSelector(agent.id)} .quick-key[data-key="esc"]`), 1);
  await until('another key is sent', () => keys() === '1,esc');
  await until('the key is ready again', () => key.isEnabled());
  await press(key, 1);
  await until('a later press is sent', () => keys() === '1,esc,1');
  await until('the key is ready again', () => key.isEnabled());
  await key.focus();
  await page.keyboard.press('Enter');
  await until('the keyboard still sends', () => keys() === '1,esc,1,1');
}

// ---------------------------------------------------------------------------------------
// The desktop's terminal: what is sent, what the status line says, and the focus

const TERM_LIVE = 'Typing goes to this agent. F6 leaves the terminal.';
const termState = async (page) => ((await textOf(page, '#term-state')) || '').replace(/\s+/g, ' ').trim();
const termSays = (page, text, what) => until(`${what}: "${text}"`, async () => await termState(page) === text);
const termReady = (page) => until('the terminal takes input', () => page.locator('.screen-keys .quick-key').first().isEnabled());
const termFocused = (page) => page.evaluate(() => !!document.activeElement?.matches('.xterm-helper-textarea'));
/** What the agent's pane received over every socket, with named keys in angle brackets. */
const termReceived = (fx) => fx.sockets.flatMap((socket) => socket.inputs).map((data) => typeof data === 'string'
  ? Buffer.from(data, 'base64').toString() : `<${[...data.key_modifiers, data.bare_key.Char ?? (data.bare_key.F ? `F${data.bare_key.F}` : data.bare_key)].join('+')}>`).join('');
/** Types without a pause for as long as `wait` takes. */
async function typeDuring(page, wait) {
  let waiting = true;
  const typing = (async () => {
    while (waiting) await page.keyboard.type('do not delete the release branch ', { delay: 40 });
  })();
  try {
    await wait();
  } finally {
    waiting = false;
    await typing;
  }
}
const nthSocket = async (fx, count, what) => {
  await until(what, () => fx.sockets.length === count);
  return fx.sockets[count - 1];
};

async function openTerminal(open, { width = 1440, height = 900, tab = 'term', setup } = {}) {
  const { page, fx } = await open({ viewport: { width, height } });
  fx.termStream = true;
  setup?.(fx);
  await openApp(page, detailHash('run-7', tab));
  if (!fx.termStreamHeld) {
    await textUntil(page, '.xterm-rows', '2. No', 'a populated terminal');
    await termReady(page);
  }
  return { page, fx };
}

// Longer than maxFlightMs in term.js: a stream that the server ends now has delivered what was typed.
// One that breaks (1006) has not, unless something came back since: see polishDeadLink.
const keysLanded = (page) => page.waitForTimeout(600);

async function polishLostKeys(open) {
  const { page, fx } = await openTerminal(open);
  await page.locator('.xterm-screen').click();
  await page.keyboard.type('please ');
  await until('typing arrives', () => termReceived(fx) === 'please ');
  await keysLanded(page);
  // The network drops while the user types on. The terminal is back in the middle of
  // the sentence, and its tail alone would say the opposite.
  fx.termStreamHeld = true;
  await fx.sockets[0].ws.close({ code: 1011, reason: 'network' });
  await termSays(page, 'Reconnecting… typing is paused.', 'a dropped stream');
  await typeDuring(page, async () => {
    await termSays(page, 'Reconnecting… some keys were not sent.', 'the first lost key');
    (await nthSocket(fx, 2, 'the next stream')).answer();
    await termReady(page);
    await termSays(page, 'Some keys were not sent. Pause, then type again.', 'the rest of the sentence');
  });
  await page.keyboard.press('Enter');
  await termSays(page, 'Some keys were not sent. Check the line.', 'the pause after the sentence');
  check(termReceived(fx) === 'please ', `part of a sentence was sent: ${JSON.stringify(termReceived(fx))}`);
  // Nothing is replayed, and typing works again.
  await page.keyboard.type('keep it');
  await until('fresh typing arrives', () => termReceived(fx) === 'please keep it');
  await termSays(page, TERM_LIVE, 'typing again');

  // Escape and Ctrl+C go through as soon as the terminal takes input, also in a burst. The
  // keys after them are still the tail of that burst.
  await keysLanded(page);
  await fx.sockets[1].ws.close({ code: 1011, reason: 'network' });
  await termSays(page, 'Reconnecting… typing is paused.', 'a second drop');
  await page.keyboard.press('Escape');
  await typeDuring(page, async () => {
    await termSays(page, 'Reconnecting… some keys were not sent.', 'keys lost again');
    (await nthSocket(fx, 3, 'the third stream')).answer();
    await termReady(page);
    await termSays(page, 'Some keys were not sent. Pause, then type again.', 'the rest of the second burst');
  });
  await page.keyboard.press('Control+c');
  await until('Ctrl+C interrupts', () => termReceived(fx) === 'please keep it<Ctrl+c>');
  await page.keyboard.press('Escape');
  await page.keyboard.type('dd');
  await until('Escape arrives', () => termReceived(fx).endsWith('<Ctrl+c><Esc>'));
  await termSays(page, 'Some keys were not sent. Check the line.', 'the pause after an interrupted burst');
  check(termReceived(fx) === 'please keep it<Ctrl+c><Esc>', `Escape let the rest of a burst through: ${termReceived(fx)}`);
  await page.keyboard.press('Escape');
  await termSays(page, TERM_LIVE, 'a key after the pause');
  await keysLanded(page);

  // A paste is all or nothing too, and pointer reports or copying are not lost typing.
  await fx.sockets[2].ws.close({ code: 1011, reason: 'network' });
  await termSays(page, 'Reconnecting… typing is paused.', 'a third drop');
  await page.keyboard.press('Shift');
  await page.keyboard.press('Control+Shift+c');
  await page.mouse.move(700, 400);
  check(await termState(page) === 'Reconnecting… typing is paused.', 'a key that sends nothing was reported as lost');
  await page.locator('.xterm-helper-textarea').evaluate((el) => {
    const paste = new ClipboardEvent('paste', { bubbles: true });
    paste.clipboardData.setData('text/plain', 'rm -rf build');
    el.dispatchEvent(paste);
  });
  await termSays(page, 'Reconnecting… some keys were not sent.', 'a lost paste');
  // Refresh is the user's own fresh start: it ends the wait at once.
  await page.locator('.screen-controls').getByRole('button', { name: 'Refresh', exact: true }).click();
  (await nthSocket(fx, 4, 'the stream after Refresh')).answer();
  await termReady(page);
  await page.locator('.xterm-helper-textarea').focus();
  await page.keyboard.type('z');
  await until('typing right after Refresh', () => termReceived(fx).endsWith('<Ctrl+c><Esc><Esc>z'));

  // Keys that the stream took just before it was cut may not have arrived, even an Enter.
  for (const [last, count] of [['do not ', 5], ['make\n', 6]]) {
    await page.keyboard.type(last);
    await until('the last keys leave', () => termReceived(fx).endsWith(last.replace('\n', '\r')));
    await fx.sockets.at(-1).ws.close({ code: 1011, reason: 'network' });
    await termSays(page, 'Reconnecting… some keys were not sent.', 'keys on their way to a cut stream');
    const next = await nthSocket(fx, count, 'the stream after the cut');
    const before = termReceived(fx);
    await typeDuring(page, async () => {
      next.answer();
      await termReady(page);
      await termSays(page, 'Some keys were not sent. Pause, then type again.', 'the rest after the cut');
    });
    await termSays(page, 'Some keys were not sent. Check the line.', 'the pause after the cut');
    check(termReceived(fx) === before, `the rest of a cut sentence was sent: ${JSON.stringify(termReceived(fx))}`);
  }

  // Polling loses keys the same way when one read fails.
  const polled = await open({ viewport: { width: 1440, height: 900 } });
  await openApp(polled.page, detailHash('run-7', 'term'));
  await textUntil(polled.page, '.xterm-rows', '2. No', 'a polled terminal');
  await termReady(polled.page);
  const received = () => polled.fx.bodies('/api/agent/term/input').map(({ data }) => Buffer.from(data, 'base64').toString()).join('');
  await polled.page.locator('.xterm-screen').click();
  await polled.page.keyboard.type('please ');
  await until('polled typing arrives', () => received() === 'please ');
  polled.fx.fail.set('/api/agent/term', { mode: 'abort', times: 1 });
  await termSays(polled.page, 'Typing is paused.', 'a failed read');
  await typeDuring(polled.page, async () => {
    await termSays(polled.page, 'Typing is paused. Some keys were not sent.', 'the first lost key while polling');
    await termReady(polled.page);
    await termSays(polled.page, 'Some keys were not sent. Pause, then type again.', 'the rest of a polled burst');
  });
  await termSays(polled.page, 'Some keys were not sent. Check the line.', 'the pause after a polled burst');
  check(received() === 'please ', `polling sent part of a sentence: ${JSON.stringify(received())}`);
}

async function polishDeadLink(open) {
  const { page, fx } = await openTerminal(open);
  const broken = { code: 1006, reason: '' };
  const output = (socket, data, cursor) => socket.ws.send(JSON.stringify({ type: 'frame', terminal: { cols: 120, rows: 24, snapshot: false,
    cursor, data: Buffer.from(data).toString('base64') } }));
  await page.locator('.xterm-screen').click();
  fx.termStreamHeld = true;
  // The network path is gone, but the browser keeps the stream open and takes the command.
  await page.keyboard.type('git stash\n');
  await until('the command leaves', () => termReceived(fx) === 'git stash\r');
  await page.waitForTimeout(1500);
  await fx.sockets[0].ws.close(broken);
  await termSays(page, 'Reconnecting… some keys were not sent.', 'a command that nothing answered');
  const second = await nthSocket(fx, 2, 'the stream after the dead one');
  second.answer();
  await termReady(page);
  await termSays(page, 'Some keys were not sent. Check the line.', 'the lost command');
  await page.keyboard.type('ls');
  await until('new typing arrives', () => termReceived(fx) === 'git stash\rls');
  await termSays(page, TERM_LIVE, 'typing after the loss');

  // Output after the keys shows that the connection was alive.
  output(second, 'echoed', '1-41');
  await textUntil(page, '.xterm-rows', 'echoed', 'the echo');
  await keysLanded(page);
  await second.ws.close(broken);
  await termSays(page, 'Reconnecting… typing is paused.', 'a break after an answer');
  const third = await nthSocket(fx, 3, 'the third stream');
  third.answer();
  await termReady(page);
  await termSays(page, TERM_LIVE, 'nothing was lost');

  // Refresh releases a dead stream before the browser gives up on it. The loss is told then.
  await page.keyboard.type('make');
  await until('more typing leaves', () => termReceived(fx).endsWith('make'));
  await keysLanded(page);
  await page.locator('.screen-controls').getByRole('button', { name: 'Refresh', exact: true }).click();
  (await nthSocket(fx, 4, 'the stream after Refresh')).answer();
  await termReady(page);
  await page.locator('.xterm-helper-textarea').focus();
  await third.ws.close(broken);
  await termSays(page, 'Some keys were not sent. Check the line.', 'the loss on the released stream');
  await page.keyboard.type('ok');
  await until('typing goes on at once', () => termReceived(fx).endsWith('ok'));
}

async function polishRollover(open) {
  const { page, fx } = await openTerminal(open);
  await page.locator('.xterm-screen').click();
  fx.termStreamHeld = true;
  // The planned rollover keeps what is typed and sends it once.
  await fx.sockets[0].ws.close({ code: 1001, reason: 'connection lifetime' });
  await termSays(page, 'Reconnecting…', 'a planned rollover');
  await page.keyboard.type('kept');
  const second = await nthSocket(fx, 2, 'the rollover stream');
  check(termReceived(fx) === '' && await termState(page) === 'Reconnecting…', 'typing during the rollover was sent early or called lost');
  second.answer();
  await until('the kept typing arrives', () => termReceived(fx) === 'kept');
  await termSays(page, TERM_LIVE, 'after the rollover');

  // When the next stream fails too, the screen may have moved on.
  await second.ws.close({ code: 1001, reason: 'connection lifetime' });
  await termSays(page, 'Reconnecting…', 'another rollover');
  await page.keyboard.type('rm -rf build');
  await page.keyboard.press('Enter');
  await (await nthSocket(fx, 3, 'a stream that fails')).ws.close({ code: 1011, reason: 'network' });
  await termSays(page, 'Reconnecting… some keys were not sent.', 'the failed rollover');
  (await nthSocket(fx, 4, 'a stream that works')).answer();
  await termReady(page);
  await termSays(page, 'Some keys were not sent. Check the line.', 'the kept typing is gone');
  await page.keyboard.type('ok');
  await until('only new typing arrives', () => termReceived(fx) === 'keptok');

  // Nor does it wait for a stream that never answers.
  await fx.sockets[3].ws.close({ code: 1001, reason: 'connection lifetime' });
  await termSays(page, 'Reconnecting…', 'a silent rollover');
  await page.keyboard.type('yes');
  const silent = await nthSocket(fx, 5, 'a stream that says nothing');
  await termSays(page, 'Reconnecting… some keys were not sent.', 'the limit of the wait');
  silent.answer();
  await termReady(page);
  await page.keyboard.press('Escape');
  await until('Escape after the silence', () => termReceived(fx) === 'keptok<Esc>');
}

async function polishStatus(open) {
  for (const [width, tab] of [[1440, 'term'], [1440, 'split'], [1100, 'split']]) {
    const where = (what) => `${width}px ${tab}: ${what}`;
    const { page, fx } = await openTerminal(open, { width, tab, setup: (it) => { it.termStreamHeld = true; } });
    if (tab === 'split' && width >= 1280) await page.click('#inspector-toggle');
    await expectCenter(page, { selected: `tab-${tab}`, panel: `panel-${tab}`, term: true }, where('the view'));
    const dimmed = () => exists(page, '.screen-dim');
    const layout = () => page.evaluate(() => ['.screen-controls', '.screen-scroll', '.screen-state'].map((sel) => {
      const r = document.querySelector(sel).getBoundingClientRect();
      return [r.left, r.top, r.width, r.height].map(Math.round).join();
    }).join(' | '));
    await termSays(page, 'Connecting to the terminal…', where('the first connect'));
    check(await exists(page, '#term-state .spinner') && !await dimmed(), where('the first connect has no spinner or dims an empty screen'));
    const still = await layout();
    const steady = async (what) => {
      await nextFrame(page);
      const now = await layout();
      check(now === still, where(`${what} moved the terminal or its controls: ${now}, was ${still}`));
      await desktopCheck(page, where(what));
    };
    (await nthSocket(fx, 1, 'the first stream')).answer();
    await termReady(page);
    const wayIn = page.getByRole('button', { name: 'Type in terminal', exact: true });
    await until(where('the way in'), () => wayIn.isVisible());
    check(await termState(page) === '', where('an unfocused terminal claims the typing'));
    await steady('the idle line');
    await wayIn.click();
    await termSays(page, TERM_LIVE, where('a focused terminal'));
    check(await termFocused(page) && !await wayIn.count(), where('the way in did not focus the terminal'));
    await steady('the focused line');

    // A drop pauses typing at once and dims the screen a little later.
    await page.evaluate(() => {
      window.termTrace = [];
      new MutationObserver(() => window.termTrace.push([performance.now(), document.getElementById('term-state').textContent.includes('Reconnecting'),
        !!document.querySelector('.screen-dim')])).observe(document.querySelector('.screen-panel'), { subtree: true, childList: true, attributes: true, characterData: true });
    });
    await fx.sockets[0].ws.close({ code: 1011, reason: 'network' });
    await until(where('the dimmed screen'), dimmed);
    const trace = await page.evaluate(() => window.termTrace);
    const paused = trace.find(([, reconnecting]) => reconnecting);
    const dark = trace.find(([, , dim]) => dim);
    check(paused && dark[0] - paused[0] >= 250, where(`the screen dimmed after ${Math.round(dark[0] - paused[0])} ms`));
    check(await termState(page) === 'Reconnecting… typing is paused.', where('a drop is not named'));
    check(Number(await page.locator('.term-stage').evaluate((el) => getComputedStyle(el).opacity)) < 1, where('the class dims nothing'));
    await steady('the reconnecting line');
    await page.keyboard.type('x');
    await termSays(page, 'Reconnecting… some keys were not sent.', where('a lost key'));
    await steady('the lost line');
    (await nthSocket(fx, 2, 'the second stream')).answer();
    await until(where('a live screen again'), async () => !await dimmed());
    await termSays(page, 'Some keys were not sent. Check the line.', where('after the burst'));
    await steady('the line after a loss');
    await page.keyboard.press('F6');
    await termSays(page, 'Some keys were not sent.', where('a loss seen from outside'));
    await steady('the loss beside the way in');
    await page.getByRole('button', { name: 'Type again', exact: true }).click();
    await termSays(page, 'Some keys were not sent. Check the line.', where('back inside'));
    await page.keyboard.type('y');
    await termSays(page, TERM_LIVE, where('typing again'));

    // Refresh shows that it is working until the next frame, without dimming the screen.
    const refresh = page.locator('.screen-controls').getByRole('button', { name: 'Refresh', exact: true });
    const busy = () => refresh.getAttribute('aria-busy');
    check(await busy() === null, where('Refresh starts busy'));
    await refresh.click();
    await until(where('a busy Refresh'), async () => await busy() === 'true');
    await steady('Refresh');
    (await nthSocket(fx, 3, 'the stream of Refresh')).answer();
    await until(where('Refresh is done'), async () => await busy() === null);
    check(!await dimmed(), where('Refresh dimmed a live terminal'));

    // A failed write stops typing until Reconnect. The banner says why.
    fx.termStreamHeld = false;
    fx.sockets[2].ws.send(JSON.stringify({ type: 'error', source: 'input', outcome: 'rejected', message: 'pane gone quiet' }));
    await textUntil(page, '.screen-feedback .banner', 'Input stopped', where('the stopped banner'));
    await termSays(page, 'Typing is paused. Some keys were not sent.', where('stopped typing'));
    await page.getByRole('button', { name: 'Reconnect', exact: true }).click();
    await until(where('Reconnect'), () => wayIn.isVisible());
  }

  // Polling: Refresh is busy until the reply, and a failed read pauses typing.
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await openApp(page, detailHash('run-7', 'term'));
  await textUntil(page, '.xterm-rows', '2. No', 'a polled terminal');
  await termReady(page);
  const refresh = page.locator('.screen-controls').getByRole('button', { name: 'Refresh', exact: true });
  fx.fail.set('/api/agent/term', { mode: 'hold', times: 1 });
  await until('a held read', () => fx.held.length === 1);
  await refresh.click();
  await until('a busy polled Refresh', async () => await refresh.getAttribute('aria-busy') === 'true');
  fx.releaseHeld();
  await until('the reply ends it', async () => await refresh.getAttribute('aria-busy') === null);
  await textUntil(page, '.xterm-rows', '2. No', 'the terminal stays');

  // A narrower window keeps its short line and has no way in of its own.
  await termReady(page);
  await page.setViewportSize({ width: 1024, height: 768 });
  await until('no desktop controls at 1024px', async () => !await exists(page, '#term-type') && await termState(page) === '');
  check(await page.locator('.xterm-helper-textarea').getAttribute('tabindex') === '0', 'the drawer tier lost the terminal from its tab order');
  // Tab leads in, so a key leads out at every width. From 720px a line names it, in place.
  for (const width of [1024, 720, 390]) {
    await page.setViewportSize({ width, height: 844 });
    await termReady(page);
    const place = () => page.evaluate(() => ['.screen-controls > :first-child', '.screen-scroll'].map((sel) => Math.round(document.querySelector(sel).getBoundingClientRect().top)).join());
    await nextFrame(page);
    const still = await place();
    await page.locator('.xterm-helper-textarea').focus();
    await termSays(page, width >= 720 ? 'F6 leaves Term.' : '', `the way out at ${width}px`);
    await nextFrame(page);
    check(await place() === still, `the way out moved the terminal at ${width}px: ${still} -> ${await place()}`);
    await page.keyboard.press('F6');
    check(!await termFocused(page) && await activeId(page) === 'composer-input', `F6 at ${width}px went to ${await activeId(page)}`);
  }
}

async function polishCopy(open, mac = false) {
  const { page, fx } = await openTerminal(open);
  await page.evaluate(() => {
    window.copies = [];
    document.addEventListener('copy', (event) => window.copies.push(event.clipboardData.getData('text/plain')));
  });
  const select = async () => {
    const line = await page.locator('.xterm-rows > div', { hasText: '? Allow edit' }).boundingBox();
    const cell = (await page.locator('.xterm-screen').boundingBox()).width / 120;
    await page.mouse.move(line.x + cell * 0.2, line.y + line.height / 2);
    await page.mouse.down();
    await page.mouse.move(line.x + cell * 11.8, line.y + line.height / 2, { steps: 4 });
    await page.mouse.up();
  };
  const selected = () => page.evaluate(() => !!document.querySelector('.xterm-selection > div'));
  await select();
  await until('a selection', selected);
  // Selected text stays readable: its own color is set as 24-bit color too.
  check(await page.locator('.xterm-rows span', { hasText: '? Allow edit' }).first().evaluate((el) => getComputedStyle(el).color) === 'rgb(10, 10, 10)',
    'selected text keeps the color it had on black');
  if (mac) {
    for (const sent of ['<Ctrl+c>', '<Ctrl+c><Ctrl+c>']) {
      await page.keyboard.press('Control+c');
      await until('Ctrl+C interrupts on a Mac', () => termReceived(fx) === sent);
    }
    check((await page.evaluate(() => window.copies)).length === 0 && await termState(page) === TERM_LIVE, 'Ctrl+C copied on a Mac');
    // The browser's own Cmd+C ends in a copy event. The key itself goes nowhere.
    await page.keyboard.press('Meta+c');
    await page.locator('.xterm-helper-textarea').evaluate((el) => el.dispatchEvent(new ClipboardEvent('copy', { bubbles: true, cancelable: true, clipboardData: new DataTransfer() })));
    await termSays(page, 'Copied.', 'the copy on a Mac');
    check(termReceived(fx) === '<Ctrl+c><Ctrl+c>', `Cmd+C sent ${termReceived(fx)}`);
    return;
  }
  await page.keyboard.down('Control');
  await page.keyboard.down('c');
  await termSays(page, 'Copied.', 'the copy');
  // Held a little too long, the same press must not interrupt.
  await page.keyboard.down('c');
  await page.keyboard.down('c');
  await page.keyboard.up('c');
  await page.keyboard.up('Control');
  await until('the selection ends', async () => !await selected());
  check(JSON.stringify(await page.evaluate(() => window.copies)) === JSON.stringify(['? Allow edit']),
    `the clipboard got ${JSON.stringify(await page.evaluate(() => window.copies))}`);
  check(termReceived(fx) === '', `copying sent ${termReceived(fx)}`);
  await termSays(page, TERM_LIVE, 'the line returns');
  await page.keyboard.press('Control+c');
  await until('Ctrl+C without a selection interrupts', () => termReceived(fx) === '<Ctrl+c>');

  // Any other way to copy ends the same way.
  await select();
  await until('another selection', selected);
  await page.locator('.xterm-helper-textarea').evaluate((el) => el.dispatchEvent(new ClipboardEvent('copy', { bubbles: true, cancelable: true, clipboardData: new DataTransfer() })));
  await termSays(page, 'Copied.', 'a copy from the menu');
  await until('its selection ends', async () => !await selected());
  await page.keyboard.press('Meta+c');
  await page.keyboard.type('k');
  await until('typing goes on', () => termReceived(fx) === '<Ctrl+c>k');

  // A Mac copies with Cmd+C, so Ctrl+C interrupts there with a selection too.
  if (mac) return;
  await polishCopy(async (options) => {
    const opened = await open(options);
    await opened.context.addInitScript(() => Object.defineProperty(navigator, 'platform', { value: 'MacIntel' }));
    return opened;
  }, true);
}

async function polishQuickKeys(open) {
  const { page, fx } = await openTerminal(open);
  const keys = () => fx.bodies('/api/agent/keys').map((body) => body.keys.join()).join(' ');
  const key = (name) => page.locator(`.screen-keys [data-key="${name}"]`);
  // From the terminal, Enter confirms there.
  await page.locator('.xterm-screen').click();
  await key(1).click();
  await until('the key', () => keys() === '1');
  check(await termFocused(page), 'a quick key took the focus from the terminal');
  await page.keyboard.press('Enter');
  await until('Enter reaches the terminal', () => termReceived(fx) === '\r');
  await page.keyboard.press('Space');
  await until('Space reaches the terminal', () => termReceived(fx) === '\r ');
  check(keys() === '1', `Enter or Space pressed the key again: ${keys()}`);

  // From elsewhere, a following key does nothing: no second press and no sent draft.
  await page.fill('#composer-input', 'half a draft');
  await key(2).click();
  await until('the second key', () => keys() === '1 2');
  await page.keyboard.press('Enter');
  await page.keyboard.press('Space');
  await page.keyboard.type('more');
  await idle(page);
  check(keys() === '1 2' && termReceived(fx) === '\r ' && fx.count('/api/agent/prompt') === 0
    && await valueOf(page, '#composer-input') === 'half a draft', 'a key after a click acted on the page');

  // From the keyboard, a quick key keeps the focus and works again.
  await page.keyboard.press('Tab');
  check(await isFocused(key(1)), 'Tab does not lead from the row of keys to its first key');
  await page.keyboard.press('Enter');
  await until('a keyboard press', () => keys() === '1 2 1');
  check(await isFocused(key(1)), 'a keyboard press lost its key');
  await page.keyboard.press('Enter');
  await until('a second keyboard press', () => keys() === '1 2 1 1');

  // Keys > Instant, in the column and in the drawer, which stays open.
  for (const width of [1440, 1024]) {
    await page.setViewportSize({ width, height: 800 });
    await page.click('#toolbar-keys');
    await inspectorTabSelected(page, 'keys', `Keys at ${width}px`);
    await page.click('#keys-mode-instant');
    const before = keys();
    await page.click('#inspector-panel-keys .quick-key[data-key="1"]');
    await until('the Instant key', () => keys() === `${before} 1`);
    await textUntil(page, '#keys-result', 'keys delivered', 'its result');
    await page.keyboard.press('Enter');
    await page.keyboard.press('Space');
    await idle(page);
    check(keys() === `${before} 1`, `${width}px: Enter or Space pressed the Instant key again`);
    await inspectorTabSelected(page, 'keys', `Keys stay open at ${width}px`);
    await tabToKey(page, 'esc');
    await page.keyboard.press('Enter');
    await until('an Instant key from the keyboard', () => keys() === `${before} 1 esc`);
    check(await page.evaluate(() => document.activeElement?.dataset?.key === 'esc'), 'the keyboard lost its Instant key');
  }
}

async function polishTerminalAfterClear(open) {
  const { page, fx } = await openTerminal(open);
  await page.locator('.xterm-screen').click();
  await page.keyboard.type('/clear\n');
  await until('typing arrives', () => termReceived(fx) === '/clear\r');
  fx.retarget = true;
  await until('the new conversation', () => hashOf(page).includes('run-7b'));
  await nthSocket(fx, 2, 'the stream of the new conversation');
  await termReady(page);
  check(await termFocused(page), 'the terminal lost the focus');
  await termSays(page, TERM_LIVE, 'typing goes on');
  await page.keyboard.type('next');
  await until('typing goes on', () => termReceived(fx) === '/clear\rnext');

  // A key that crosses the next change is refused, so the rest of its sentence is not sent.
  fx.retarget = false;
  const { ws } = fx.sockets[1];
  await page.keyboard.type(' do n');
  await until('the start of the sentence arrives', () => termReceived(fx).endsWith('next do n'));
  ws.send(JSON.stringify({ type: 'error', source: 'input', outcome: 'target_changed', message: 'The agent changed.' }));
  await ws.close({ code: 4409, reason: 'target changed' });
  await typeDuring(page, async () => {
    await nthSocket(fx, 3, 'the stream of the conversation after that');
    await termReady(page);
    await termSays(page, 'Some keys were not sent. Pause, then type again.', 'the rest of a refused sentence');
  });
  check(termReceived(fx).endsWith('next do n'), `the rest of a refused sentence was sent: ${JSON.stringify(termReceived(fx))}`);

  // Another agent's terminal does not take the focus over.
  const other = row(fx, 'live:dev:8', 'busy');
  fx.rows = [other];
  await page.evaluate((hash) => { window.location.hash = hash; }, detailHash('run-8', 'term', other.id));
  await until('the other terminal', () => hashOf(page).includes('run-8'));
  await termReady(page);
  check(!await termFocused(page), "another agent's terminal took the focus");

  // The same for a key in an input request, which polling and streams without the grant use.
  const posted = await openTerminal(open, { setup: (it) => { it.termStreamInput = false; } });
  const inputs = () => posted.fx.bodies('/api/agent/term/input').map(({ agent, data }) => `${agent.session_id}:${Buffer.from(data, 'base64')}`).join();
  await posted.page.locator('.xterm-screen').click();
  posted.fx.fail.set('/api/agent/term/input', { mode: 'hold', times: 1 });
  await posted.page.keyboard.type('d');
  await until('a key in a request', () => posted.fx.held.length === 1);
  // Only the open request can say that the key is in doubt by now.
  await keysLanded(posted.page);
  posted.fx.retarget = true;
  await until('its new conversation', () => hashOf(posted.page).includes('run-7b'));
  await nthSocket(posted.fx, 2, 'the stream of its new conversation');
  await termReady(posted.page);
  await posted.page.keyboard.type('o it');
  await termSays(posted.page, 'Some keys were not sent. Check the line.', 'the rest of a posted sentence');
  check(inputs() === 'conv-1:d', `the rest of a posted sentence was sent: ${inputs()}`);
  await posted.page.keyboard.type('x');
  await until('typing after the pause', () => inputs() === 'conv-1:d,conv-2:x');
}

async function polishTerminalFocus(open) {
  const { page, fx } = await openTerminal(open, { tab: 'timeline', setup: (it) => {
    // A Claude agent waiting on its terminal offers 'Respond in terminal'.
    it.live = { ref: { id: AGENT_ID, kind: 'claude', session_id: 'conv-1' } };
    it.termStreamHeld = true;
  } });
  // The control ends with the focus where the user answers, and the press that did it
  // is not typed there, however long it is held.
  await until('the timeline', () => exists(page, '#timeline .event'));
  await page.getByRole('button', { name: 'Respond in terminal' }).focus();
  await page.keyboard.down('Enter');
  await until('Respond in terminal focuses Term', () => termFocused(page));
  (await nthSocket(fx, 1, 'the stream')).answer();
  fx.termStreamHeld = false;
  await termReady(page);
  await page.keyboard.down('Enter');
  await page.keyboard.down('Enter');
  await page.keyboard.up('Enter');
  await termSays(page, TERM_LIVE, 'the focused Term');
  check(termReceived(fx) === '', `the held press was typed: ${JSON.stringify(termReceived(fx))}`);
  await page.keyboard.press('Enter');
  await until('a new press is typing', () => termReceived(fx) === '\r');

  // Inside, Tab and Shift+Tab belong to the agent. F6 leaves, to the prompt box.
  await page.keyboard.press('Shift+Tab');
  await until('Shift+Tab goes to the agent', () => termReceived(fx) === '\r<Shift+Tab>');
  await page.keyboard.press('F6');
  check(await activeId(page) === 'composer-input', `F6 went to ${await activeId(page)}`);
  await until('the way in returns', () => exists(page, '#term-type'));
  // Outside, Tab passes the terminal in both directions.
  await tabUntil(page, 'term-type', { shift: true });
  await tabUntil(page, 'composer-input');
  check(termReceived(fx) === '\r<Shift+Tab>', 'Tab entered the terminal');
  await tabUntil(page, 'term-type', { shift: true });
  await page.keyboard.press('Enter');
  await until('the way in', () => termFocused(page));
  await page.keyboard.press('Control+F6');
  await until('F6 with a modifier goes to the agent', () => termReceived(fx) === '\r<Shift+Tab><Ctrl+F6>');

  // The black area around the output belongs to the terminal.
  await page.keyboard.press('F6');
  await page.setViewportSize({ width: 1440, height: 1400 });
  const empty = await until('an empty area', () => page.evaluate(() => {
    const panel = document.querySelector('.screen-scroll').getBoundingClientRect();
    const stage = document.querySelector('.term-stage').getBoundingClientRect();
    return panel.bottom - stage.bottom > 60 && { x: panel.left + 80, y: (stage.bottom + panel.bottom) / 2 };
  }));
  await page.mouse.click(empty.x, empty.y);
  await until('a click below the output focuses the terminal', () => termFocused(page));
  await page.keyboard.type('n');
  await until('its typing arrives', () => termReceived(fx).endsWith('<Ctrl+F6>n'));

  // Selecting Term does not focus it: a stray Enter would reach the agent.
  await page.click('#tab-timeline');
  await until('the timeline again', () => exists(page, '#timeline .event'));
  await page.click('#tab-term');
  await termReady(page);
  check(await activeId(page) === 'tab-term', 'selecting Term moved the focus');

  // Without a prompt box, F6 leaves to the selected view's tab.
  fx.live = { ...fx.live, can_prompt: false, prompt_unavailable: 'No prompt here.' };
  await until('a disabled prompt box', () => page.locator('#composer-input').isDisabled());
  await page.click('#term-type');
  await until('the terminal has the focus', () => termFocused(page));
  await page.keyboard.press('F6');
  check(await activeId(page) === 'tab-term', `F6 without a prompt box went to ${await activeId(page)}`);

  // The way in leaves with the connection. Its focus stays beside it.
  await page.focus('#term-type');
  fx.termStreamHeld = true;
  await fx.sockets.at(-1).ws.close({ code: 1011, reason: 'network' });
  await until('the focus stays in the status row', () => page.evaluate(() => document.activeElement?.matches('.screen-feedback')));
  fx.termStreamHeld = false;
  fx.sockets.at(-1).answer?.();
  await until('the way in has the focus again', async () => await activeId(page) === 'term-type');
}

async function polishTerminalColors(open) {
  const { page } = await openTerminal(open);
  const style = await page.locator('.xterm-rows span', { hasText: '$ cargo test' }).first().evaluate((el) => {
    const { color, backgroundColor } = getComputedStyle(el);
    return [color, backgroundColor];
  });
  check(style[0] === `rgb(${SCREEN_RED.join(', ')})` && style[1] === `rgb(${SCREEN_GREEN.join(', ')})`,
    `24-bit colors render as ${style.join(' on ')}`);
}

// ---------------------------------------------------------------------------------------
// Everyday use at every width

const terminalRoom = (page) => page.locator('.screen-scroll').evaluate((el) => ({ width: el.clientWidth, content: el.scrollWidth, height: el.clientHeight, tall: el.scrollHeight }));

async function everydayInspectorWidth(open) {
  const { page } = await open({ viewport: { width: 1440, height: 900 } });
  await openDetail(page);
  const edge = page.locator('#inspector-resizer');
  const layout = () => page.evaluate(() => {
    const rect = (sel) => document.querySelector(sel).getBoundingClientRect();
    const handle = document.querySelector('#inspector-resizer');
    return { inspector: Math.round(rect('#detail-inspector').width), center: Math.round(rect('.detail-page').width),
      now: Number(handle?.getAttribute('aria-valuenow')), max: Number(handle?.getAttribute('aria-valuemax')) };
  });
  const width = async (expected, what) => {
    let last;
    try {
      await until(what, async () => { last = await layout(); return Math.abs(last.inspector - expected) <= 1 && last.now === last.inspector; });
    } catch (e) { throw new Error(`${e.message}; layout ${JSON.stringify(last)}`); }
    return last;
  };
  const drag = async (dx, release = true) => {
    const box = await edge.boundingBox();
    const x = box.x + box.width / 2;
    await page.mouse.move(x, 450);
    await page.mouse.down();
    await page.mouse.move(x + dx / 2, 460, { steps: 4 });
    await page.mouse.move(x + dx, 460, { steps: 4 });
    if (release) await page.mouse.up();
  };
  const start = (await layout()).inspector;
  check(await edge.getAttribute('role') === 'separator' && await edge.getAttribute('aria-controls') === 'detail-inspector', 'the edge is not a labelled separator');
  await drag(-120);
  await width(start + 120, 'dragging widens the inspector');
  await desktopCheck(page, 'a wider inspector');

  await drag(-900);
  const widest = await layout();
  check(widest.inspector === widest.max && widest.center >= 479, `the widest inspector squeezed the center: ${JSON.stringify(widest)}`);
  await desktopCheck(page, 'the widest inspector');
  await drag(700 - 1440 + widest.inspector, false);
  await page.keyboard.press('Escape');
  await page.mouse.up();
  await width(widest.inspector, 'Escape cancels a drag');

  await edge.focus();
  await page.keyboard.press('Home');
  await width(280, 'Home selects the narrowest width');
  await page.keyboard.press('ArrowLeft');
  const stepped = (await layout()).inspector;
  check(stepped > 280, 'ArrowLeft did not widen the inspector');
  await page.keyboard.press('Shift+ArrowLeft');
  const chosen = (await layout()).inspector;
  check(chosen - stepped > stepped - 280, 'Shift did not take a larger step');

  await page.reload();
  await until('the reloaded inspector', () => exists(page, '#inspector-resizer'), NAVIGATION_TIMEOUT);
  await width(chosen, 'the width survives a reload');
  // A narrower window clamps the shown width without forgetting the choice.
  await edge.focus();
  await page.keyboard.press('End');
  const wide = (await layout()).inspector;
  await page.setViewportSize({ width: 1280, height: 900 });
  await until('a narrower window keeps the center usable', async () => (await layout()).center >= 479);
  await page.setViewportSize({ width: 1440, height: 900 });
  await width(wide, 'the chosen width returns with the room');
  await edge.dblclick();
  await width(start, 'a double-click restores the default width');

  await page.setViewportSize({ width: 1024, height: 768 });
  await until('the drawer has no edge to drag', async () => !await exists(page, '#inspector-resizer'));
}

async function everydaySteadyStatus(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  await openList(page);
  await until('the first update', async () => (await textOf(page, '#workbench-connection .workbench-full-label')).startsWith('updated'));
  await page.evaluate(() => {
    const bar = document.getElementById('workbench-connection');
    window.__labels = [];
    const note = () => window.__labels.push([...bar.querySelectorAll('span')].map((el) => el.textContent).join('|') + bar.querySelector('path').getAttribute('d') + bar.className);
    new MutationObserver(note).observe(bar, { subtree: true, childList: true, characterData: true, attributes: true });
  });
  // Slow replies would show any label that follows the request.
  const reads = fx.count('/api/agents');
  for (let i = 0; i < 3; i += 1) {
    await holdResponse(page, '/api/agents');
    await waitForHeldResponse(page);
    await nextFrame(page);
    check(!(await textOf(page, '#workbench-connection')).includes('Refreshing'), 'a background poll changed the status label');
    await releaseResponse(page);
    await idle(page);
  }
  check(fx.count('/api/agents') >= reads + 3, 'the list stopped polling');
  const busy = (await page.evaluate(() => window.__labels)).filter((label) => /Refreshing|Sync|Connecting/.test(label));
  check(!busy.length, `the status label flickered: ${busy[0]}`);

  await holdResponse(page, '/api/agents');
  await page.locator('#workbench-bar').getByRole('button', { name: 'Refresh', exact: true }).click();
  await textUntil(page, '#workbench-connection', 'Refreshing…', 'a requested refresh says so');
  await waitForHeldResponse(page);
  await releaseResponse(page);
  await textUntil(page, '#workbench-connection', 'updated', 'the finished refresh');
}

const paletteQuestion = (token) => ({ token, questions: [
  { id: 'color', header: 'Color', question: 'Which color?', multiple: false, custom: true, options: [{ label: 'Red' }, { label: 'Blue' }] },
  { id: 'extras', header: 'Extras', question: 'Which extras?', multiple: true, custom: false, options: [{ label: 'Light' }, { label: 'Dense' }] },
] });

async function everydayKeptAnswers(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 844 } });
  fx.live = { run: 'run-7', pending_question: paletteQuestion('one') };
  await openDetail(page);
  const form = page.locator('.question-form');
  const other = form.locator('.question-custom input').first();
  const light = form.getByRole('checkbox', { name: 'Light' });
  check(await textOf(page, '.question-missing') === 'Still to answer: Color, Extras', `unanswered hint: ${await textOf(page, '.question-missing')}`);
  await other.fill('teal');
  await textUntil(page, '.question-missing', /^Still to answer: Extras$/, 'the hint follows the answers');
  await light.check();
  await until('nothing is left to answer', async () => !await exists(page, '.question-missing'));
  await until('complete answers can be submitted', () => form.getByRole('button', { name: 'Submit answers' }).isEnabled());

  // Another tab, then another agent. Its question has its own answers.
  await page.click('#tab-term');
  await page.click('#answer-in-timeline');
  await until('the form returns with focus', () => page.evaluate(() => document.activeElement.matches('.question-form')));
  check(await other.inputValue() === 'teal' && await light.isChecked(), 'a tab change lost the answers');
  fx.live = { run: 'run-8', pending_question: paletteQuestion('two') };
  await page.evaluate((hash) => { location.hash = hash; }, detailHash('run-8', 'timeline', 'live:dev:8'));
  await until('the other agent asks with empty answers', async () => await form.isVisible() && await other.inputValue() === '' && !await light.isChecked());
  fx.live = { run: 'run-7', pending_question: paletteQuestion('one') };
  await page.goBack();
  await until('the first answers return', async () => await form.isVisible() && await other.inputValue() === 'teal' && await light.isChecked());
  check(fx.count('/api/agent/question/answer') === 0, 'moving between agents sent an answer');
  await form.getByRole('button', { name: 'Submit answers' }).press('Enter');
  await until('answers sent once', () => fx.count('/api/agent/question/answer') === 1);
  check(JSON.stringify(fx.bodies('/api/agent/question/answer')[0].submission.answers) === JSON.stringify([
    { id: 'color', choices: [], text: 'teal' }, { id: 'extras', choices: [0], text: null }]), 'the wrong answers were sent');
}

async function everydayPhoneTriage(open) {
  const { page, fx } = await open({ viewport: { width: 320, height: 640 } });
  const group = { id: 0, name: 'First' };
  const waits = [row(fx, AGENT_ID, 'waiting', { tab_group: group }), row(fx, 'live:dev:8', 'waiting', { tab_group: { id: 1, name: 'Second' } }),
    row(fx, 'live:dev:9', 'waiting', { tab_group: { id: 1, name: 'Second' } })];
  const idleRow = row(fx, 'live:dev:20', 'idle', { tab_group: group });
  fx.rows = [...waits, idleRow];
  const prompt = (token) => ({ ref: undefined, pending_permission: permissionPrompt(token, JSON.stringify({ command: `echo ${token}` })) });
  fx.live = { ...prompt('one'), run: 'run-7' };
  delete fx.live.ref;
  await openList(page);
  await page.locator(`${cardSelector(AGENT_ID)} .agent-open-area`).press('Enter');
  await page.locator('.permission-card').waitFor();
  check(await exists(page, '#tab-timeline[aria-selected="true"]') && await isFocused(page.locator('.detail-page')),
    'a card with a web prompt did not open on Timeline with the page focused');
  check(await textOf(page, '.permission-command') === 'echo one', 'a phone card hides the command');
  check(!await exists(page, '#next-bar'), 'Next was offered before the agent was answered');
  await desktopCheck(page, 'permission card at 320px');
  await touchTargets(page, 'permission card at 320px', '.permission-card');

  fx.rows = [{ ...waits[0], state: 'busy' }, ...waits.slice(1), idleRow];
  await page.getByRole('button', { name: 'Allow once' }).press('Enter');
  fx.live.state = 'busy';
  await textUntil(page, '#next-bar', '2 more agents need you.', 'the answered agent offers the next one');
  check(await page.evaluate(() => document.activeElement !== document.body), 'answering dropped the focus');
  await desktopCheck(page, 'Next at 320px');
  await touchTargets(page, 'Next at 320px', '#next-bar');
  const entries = await page.evaluate(() => history.length);
  fx.live = { run: 'run-8', pending_permission: permissionPrompt('two', JSON.stringify({ command: 'echo two' })) };
  await page.click('#detail-next-waiting');
  await until('Next opens the following agent on its prompt', async () =>
    hashOf(page).startsWith(`#/a/${encodeURIComponent('live:dev:8')}?`) && await textOf(page, '.permission-command') === 'echo two'
    && await isFocused(page.locator('.detail-page')));
  check(await page.evaluate(() => history.length) === entries, 'Next added a history entry');
  await page.goBack();
  await until('Back returns to the list, not the answered agent', async () => await exists(page, 'li.agent-card') && !await exists(page, '.detail-page'));
}

const toolEvent = (revision, tool, text = tool.name) => ({ revision, kind: 'tools', time: time(revision), truncated: false, markdown: `${text}\n${JSON.stringify({
  call_id: null, turn_id: null, worker_id: null, parent_call_id: null, source_event: 'PostToolUse', arguments: null, output: null, error: null,
  duration_ms: null, output_unavailable: false, metadata_truncated: false, metadata_redacted: false, identity: null, ...tool })}` });
const payload = (value, extra = {}) => ({ text: typeof value === 'string' ? value : JSON.stringify(value), format: typeof value === 'string' ? 'text' : 'json',
  original_bytes: 10, redacted: false, truncated: false, attachments_omitted: false, ...extra });

async function everydayToolRecords(open) {
  for (const width of [320, 1280]) {
    const { page, fx } = await open({ viewport: { width, height: 800 } });
    fx.toolEvents = [
      toolEvent(1, { name: 'Bash', call_id: 'a', status: 'started', arguments: payload({ command: `cargo test ${XSS(6)}`, timeout: 5 }) }),
      toolEvent(2, { name: 'Bash', call_id: 'a', status: 'completed', duration_ms: 2400, output: payload({ stdout: `ok ${XSS(8)} ${'long'.repeat(80)}`, stderr: '' }) }),
      toolEvent(3, { name: 'Read', call_id: 'b', status: 'failed', arguments: payload({ file_path: '/w/a\u202Eb.rs' }), error: payload('No such file') }),
      { revision: 4, kind: 'tools', time: '', markdown: 'plain **text** record', truncated: false },
    ];
    await openDetail(page);
    await domClick(page, '.tools-group');
    const reader = width < 720 ? '#sheet-reader' : '#inspector-panel-reader';
    await until(`readable tool records at ${width}px`, () => exists(page, `${reader} .tool-record`));
    const records = await page.locator(`${reader} .tool-record`).allTextContents();
    check(records.length === 3, `a call and its result were not joined: ${records.length} records`);
    check(records[0].includes('completed') && records[0].includes(`cargo test ${XSS(6)}`) && records[0].includes(`ok ${XSS(8)}`) && !records[0].includes('call_id'),
      `Bash record: ${records[0].slice(0, 200)}`);
    check(records[1].includes('/w/a\\u202Eb.rs') && await textOf(page, `${reader} .tool-error`) === 'No such file', `failed record: ${records[1]}`);
    check(records[2].includes('plain **text** record'), 'an event without a capture lost its text');
    await noInjection(page);
    await desktopCheck(page, `tool records at ${width}px`);
    await page.locator(`${reader} summary`).first().click();
    check(await page.locator(`${reader} details`).first().evaluate((el) => el.open && el.textContent.includes('"timeout": 5')), 'other arguments do not open');
    const summaries = await page.locator(`${reader} summary`).count();
    const reached = new Set();
    for (let i = 0; i < 14; i += 1) {
      await page.keyboard.press('Tab');
      reached.add(await page.evaluate((sel) => [...document.querySelectorAll(`${sel} summary`)].indexOf(document.activeElement), reader));
    }
    reached.delete(-1);
    check(width >= 720 || reached.size === summaries, `Tab reaches ${reached.size} of ${summaries} summaries`);
    await page.locator(reader).getByRole('button', { name: 'Load older records' }).click();
    await textUntil(page, reader, 'older tool record', 'older records without events keep their text');
  }
}

async function everydayCitedLine(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 844 } });
  fx.readerHtml = '<p><a href="#" data-file-path="src/relay.rs" data-file-line="212">src/relay.rs:212</a> and'
    + ' <a href="#" data-file-path="src/relay.rs" data-file-line="9000">src/relay.rs:9000</a> <a href="#" data-file-path="src/relay.rs" data-file-line="212">the drain</a>'
    + ' <a href="#" data-file-path="logs/app:2026-01-02">logs/app:2026-01-02</a></p>';
  await page.route((url) => url.origin === ORIGIN && url.pathname === '/api/file', (route) =>
    route.fulfill({ status: 200, json: { text: Array.from({ length: 400 }, (_, i) => `line ${i + 1} ${i === 211 ? XSS(10) : ''}`).join('\n'), truncated: false } }));
  await openDetail(page);
  await domClick(page, '.event-read');
  const links = page.locator('#sheet-reader a[data-file-path]');
  const closed = async () => {
    await page.keyboard.press('Escape');
    await until('the preview closes', async () => !await exists(page, '#sheet-file'));
  };
  await links.nth(2).press('Enter');
  await textUntil(page, '#sheet-file .file-line-cited', 'line 212 ', 'a link whose text names no line');
  await closed();
  await links.nth(3).press('Enter');
  await textUntil(page, '#sheet-file', 'line 400', 'a name that ends like a line');
  check(await textOf(page, '#sheet-file h2') === 'logs/app:2026-01-02' && !await exists(page, '#sheet-file .file-line-cited'), 'a file name was read as a line');
  await closed();
  await links.first().press('Enter');
  await until('the cited line is marked and in view', () => page.evaluate(() => {
    const line = document.querySelector('#sheet-file .file-line-cited');
    const box = document.querySelector('#sheet-file .sheet-body').getBoundingClientRect();
    const rect = line?.getBoundingClientRect();
    return rect && line.textContent.startsWith('line 212 ') && rect.top >= box.top && rect.bottom <= box.bottom;
  }));
  check(await textOf(page, '#sheet-file h2') === 'src/relay.rs:212', 'the title leaves out the line');
  await noInjection(page);
  await noHorizontalOverflow(page, 'a cited line');
  await page.keyboard.press('Escape');
  await until('focus returns to the link', () => isFocused(links.first()));
  await links.nth(1).press('Enter');
  await textUntil(page, '#sheet-file', 'line 400', 'a line past the end still shows the file');
  check(!await exists(page, '#sheet-file .file-line-cited'), 'a missing line was marked');
}

async function everydayLatest(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 844 } });
  await openDetail(page);
  await until('timeline pinned', async () => (await scrollState(page)).atBottom);
  check(!await exists(page, '#timeline-latest'), 'Latest shown at the end');
  const up = () => page.evaluate(() => { document.getElementById('timeline').scrollTop = 0; });
  await up();
  await page.locator('#timeline-latest').press('Enter');
  await until('Latest returns to the end', async () => (await scrollState(page)).atBottom && !await exists(page, '#timeline-latest'));
  check(await activeId(page) === 'tab-timeline', 'Latest left with the focus');
  await up();
  await page.locator('#timeline-latest').waitFor();
  await page.locator('#composer-input').fill('Carry on');
  await page.click('#composer-send');
  await until('sending moves to the end', async () => (await scrollState(page)).atBottom);
  check(fx.count('/api/agent/prompt') === 1, 'the message was not sent once');
}

async function everydayReadableTerminal(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 700 } });
  await openApp(page, detailHash('run-7', 'term'));
  await terminalFits(page);
  let room = await terminalRoom(page);
  check(Math.abs(await terminalText(page) - 11) < 0.2 && room.content > room.width, `phone text is ${await terminalText(page)}px`);
  await desktopCheck(page, 'readable terminal at 390px');
  await page.click('#term-text-size');
  await until('Fit width shows every column', async () => { room = await terminalRoom(page); return room.content <= room.width; });
  check(await terminalText(page) < 10 && await textOf(page, '#term-text-size') === 'Larger text', 'Fit width kept the larger text');
  // The choice holds for the next agent's terminal.
  await page.evaluate((hash) => { location.hash = hash; }, detailHash('run-8', 'term', 'live:dev:8'));
  await until('the next terminal keeps the choice', async () => await textOf(page, '#term-text-size') === 'Larger text' && await terminalText(page) < 10);
  await page.click('#term-text-size');
  await until('Larger text returns', async () => Math.abs(await terminalText(page) - 11) < 0.2);
  await page.setViewportSize({ width: 1920, height: 1000 });
  await until('a wide panel caps the text', async () => { room = await terminalRoom(page); return await terminalText(page) <= 18.1 && await terminalText(page) > 12 && room.content <= room.width; });
  check(!await exists(page, '#term-text-size'), 'a readable terminal offers a text size');
  check(!fx.problems.length, 'fixture problems');
}

async function everydaySettledKeys(open) {
  const { page, context, fx } = await open({ viewport: { width: 390, height: 700 }, clock: true });
  const own = row(fx, AGENT_ID, 'waiting', { tab_group: { id: 0, name: 'First' } });
  fx.rows = [own];
  await openList(page);
  const key = page.locator(`${cardSelector(AGENT_ID)} .quick-key[data-key="1"]`);
  await key.waitFor();
  const top = async () => (await key.boundingBox()).y;
  const before = await top();
  // Page time stands still, so the press below lands just after the card moved.
  await pauseClock(context, page);
  fx.rows = [own, row(fx, 'live:dev:8', 'waiting', { tab_group: { id: 1, name: 'Second' } })];
  await refreshFixture(page, fx, '/api/agents');
  await until('another waiting agent moves the card', async () => await top() > before + 20);
  await key.click();
  await context.clock.runFor(100);
  check(fx.count('/api/agent/keys') === 0, 'a press on a card that just moved sent a key');
  await textUntil(page, '#toast', 'The list just moved. No key was sent.', 'the dropped press');
  await key.press('Enter');
  await until('the keyboard sends at once', () => fx.count('/api/agent/keys') === 1);
  await context.clock.runFor(500);
  await until('the key is ready again', () => key.isEnabled());
  await key.click();
  await until('a press on a settled card sends its key', () => fx.count('/api/agent/keys') === 2);
  await context.clock.runFor(500);

  // A new agent can appear just where the finger comes down.
  const { x, y } = await key.boundingBox();
  const added = row(fx, 'live:dev:9', 'waiting', { tab_group: own.tab_group });
  fx.rows = [added, ...fx.rows];
  await refreshFixture(page, fx, '/api/agents');
  const addedKey = page.locator(`${cardSelector(added.id)} .quick-key[data-key="1"]`);
  await addedKey.waitFor();
  await addedKey.click();
  await context.clock.runFor(100);
  check(fx.count('/api/agent/keys') === 2, `a press at ${x},${y} answered an agent that had just appeared`);
  await context.clock.runFor(500);
  await addedKey.click();
  await until('its keys work once it has settled', () => fx.count('/api/agent/keys') === 3);
  await context.clock.runFor(500);

  // So can the keys of an agent that starts waiting, on a card that stays where it is.
  const busy = row(fx, 'live:dev:10', 'busy', { tab_group: own.tab_group });
  fx.rows = [busy, ...fx.rows];
  await refreshFixture(page, fx, '/api/agents');
  await page.locator(cardSelector(busy.id)).waitFor();
  await context.clock.runFor(500);
  fx.rows = [row(fx, busy.id, 'waiting', { tab_group: own.tab_group }), ...fx.rows.slice(1)];
  await refreshFixture(page, fx, '/api/agents');
  const startedKey = page.locator(`${cardSelector(busy.id)} .quick-key[data-key="1"]`);
  await startedKey.click();
  await context.clock.runFor(100);
  check(fx.count('/api/agent/keys') === 3, 'a press answered an agent that had just started waiting');
}

/** Changes above the screen leave the cards in place, so their keys work at once. */
async function everydayAnchoredKeys(open) {
  const { page, context, fx } = await open({ viewport: { width: 390, height: 700 }, clock: true });
  const reply = (text) => ({ last_reply: { text, truncated: false } });
  const first = row(fx, 'live:dev:8', 'busy', reply('Short'));
  const rest = Array.from({ length: 12 }, (_, i) => row(fx, `live:dev:${20 + i}`, 'waiting'));
  fx.rows = [first, ...rest];
  await openList(page);
  const key = page.locator(`${cardSelector(rest.at(-1).id)} .quick-key[data-key="1"]`);
  await key.scrollIntoViewIfNeeded();
  const y = (await key.boundingBox()).y;
  await pauseClock(context, page);
  fx.rows = [row(fx, 'live:dev:8', 'busy', reply(FILLER)), ...rest];
  await refreshFixture(page, fx, '/api/agents');
  await textUntil(page, cardSelector('live:dev:8'), FILLER, 'the longer reply');
  await context.clock.runFor(20);
  check(Math.abs((await key.boundingBox()).y - y) <= 4, 'the browser did not hold the cards in place');
  await key.click();
  await until('the key was sent', () => fx.count('/api/agent/keys') === 1);
}

async function everydayFailedAnswer(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 700 } });
  const others = [row(fx, 'live:dev:8', 'waiting'), row(fx, 'live:dev:9', 'waiting')];
  fx.rows = [row(fx, AGENT_ID, 'waiting'), ...others];
  fx.live = { run: 'run-7', pending_permission: permissionPrompt('one', JSON.stringify({ command: 'echo one' })) };
  await openDetail(page);
  const allow = page.getByRole('button', { name: 'Allow once' });
  fx.fail.set('/api/agent/question/answer', { mode: 'reply', times: 1, status: 503, body: { error: { code: 'unavailable', message: 'Not now.' } } });
  await allow.press('Enter');
  await page.locator('.permission-card [role="alert"]').waitFor();
  await until('the decision can be sent again', () => allow.isEnabled());
  check(await page.locator('#toast.toast-visible').count() === 0, 'a message covers the answer buttons');
  check(await page.evaluate(() => document.activeElement !== document.body), 'a failed answer dropped the focus');
  await desktopCheck(page, 'a failed answer at 390px');

  // A long name wraps, and a failure is also a message while its card is out of view.
  const failure = (code, message) => ({ mode: 'reply', times: 1, status: 409, body: { error: { code, message } } });
  const longName = `No agent matches peer-detail:v1:${'a'.repeat(64)}`;
  fx.fail.set('/api/agent/question/answer', failure('unavailable', longName));
  await allow.press('Enter');
  await textUntil(page, '.permission-card [role="alert"]', longName, 'a long failure');
  await desktopCheck(page, 'a long failure at 390px');
  await until('the decision can be sent once more', () => allow.isEnabled());
  fx.fail.set('/api/agent/question/answer', failure('unavailable', 'Not now either.'));
  await holdResponse(page, '/api/agent/question/answer');
  await allow.press('Enter');
  await waitForHeldResponse(page);
  await page.evaluate(() => { document.getElementById('timeline').scrollTop = 0; });
  await nextFrame(page);
  await releaseResponse(page);
  await textUntil(page, '#toast.toast-error', 'Not now either.', 'a failure out of view');
  await page.click('#timeline-answer');
  await page.click('#toast');
  await until('the decision can be sent again after that', () => allow.isEnabled());

  // Refused because the prompt was answered elsewhere: the card goes, its failure stays.
  fx.fail.set('/api/agent/question/answer', failure('question_closed', 'This prompt has closed.'));
  await holdResponse(page, '/api/agent/question/answer');
  await allow.press('Enter');
  await waitForHeldResponse(page);
  fx.live.pending_permission = null;
  await releaseResponse(page);
  await until('the closed prompt leaves', async () => !await exists(page, '.permission-card'), 15000);
  await textUntil(page, '#toast.toast-error', 'This prompt has closed.', 'a refused decision says so');
  await page.click('#toast');
  fx.live.pending_permission = permissionPrompt('four', JSON.stringify({ command: 'echo four' }));
  await until('another prompt', () => allow.isEnabled().catch(() => false), 15000);

  // The prompt closes before the agent stops waiting. Next stays, and hands on its focus.
  await allow.press('Enter');
  const next = page.locator('#detail-next-waiting');
  await next.waitFor();
  await page.evaluate(() => {
    window.__nextGone = false;
    new MutationObserver(() => { window.__nextGone ||= !document.getElementById('next-bar'); }).observe(document.body, { subtree: true, childList: true });
  });
  await fixturePoll(page, fx);
  await fixturePoll(page, fx);
  check(!await page.evaluate(() => window.__nextGone), 'Next left while the agent still reported waiting');
  await next.focus();
  fx.live.pending_question = paletteQuestion('two');
  await until('a new question takes the bar away', async () => await exists(page, '.question-form') && !await exists(page, '#next-bar'), 15000);
  check(await activeId(page) === 'tab-timeline', 'the bar left with the focus');

  // A question that follows an answered one at once takes the focus.
  await page.locator('.question-custom input').fill('teal');
  await page.getByRole('checkbox', { name: 'Light' }).check();
  await holdResponse(page, '/api/agent/question/answer');
  await page.getByRole('button', { name: 'Submit answers' }).press('Enter');
  await waitForHeldResponse(page);
  fx.live.pending_question = paletteQuestion('three');
  await releaseResponse(page);
  await until('the following question has the focus', async () => await page.locator('.question-custom input').inputValue().catch(() => null) === ''
    && await page.evaluate(() => document.activeElement.matches('.question-form')), 15000);
  check(fx.count('/api/agent/question/answer') === 6, 'an answer was sent twice');

  // An answer that fails after its page was left is a message that names the agent.
  await page.locator('.question-custom input').fill('mauve');
  await page.getByRole('checkbox', { name: 'Light' }).check();
  fx.fail.set('/api/agent/question/answer', failure('unavailable', 'Not from here.'));
  await holdResponse(page, '/api/agent/question/answer');
  const asked = await textOf(page, '#detail-header h1');
  await page.getByRole('button', { name: 'Submit answers' }).press('Enter');
  await waitForHeldResponse(page);
  await page.evaluate(() => { location.hash = '#/'; });
  await until('the list replaces the question', async () => !await exists(page, '.question-form'));
  await releaseResponse(page);
  await textUntil(page, '#toast.toast-error', `${asked}: Not from here.`, 'a failure after leaving');
}

/** An answer can still be on its way when its page is left and opened again. */
async function everydayAnswerInFlight(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 700 } });
  const answer = '/api/agent/question/answer';
  fx.rows = [row(fx, AGENT_ID, 'waiting')];
  fx.live = { run: 'run-7', pending_permission: permissionPrompt('one', JSON.stringify({ command: 'echo one' })) };
  await openList(page);
  const card = page.locator(`${cardSelector(AGENT_ID)} .agent-open-area`);
  const allow = page.getByRole('button', { name: 'Allow once' });
  const deny = page.getByRole('button', { name: 'Deny' });
  // The request stays on its way, so the host still lists the prompt as open.
  const leaveWhileSending = async () => {
    fx.fail.set(answer, { mode: 'hold', times: 1 });
    await allow.press('Enter');
    await until('the decision is on its way', () => fx.held.length === 1);
    await page.goBack();
    await card.click();
    await deny.waitFor();
    await waitPolls(page, fx, 2);
    check(await deny.isDisabled() && await allow.isDisabled(), 'another decision could be sent while one was on its way');
  };
  const sendAnswer = async () => {
    const [status, json] = fixtureReply(fx, fx.log.findLast((entry) => entry.path === answer));
    await fx.held.shift().fulfill({ status, json });
  };
  await card.click();
  await allow.waitFor();

  // Its failure makes the decision available again.
  await leaveWhileSending();
  await fx.held.shift().fulfill({ status: 503, json: { error: { code: 'unavailable', message: 'Not now.' } } });
  await textUntil(page, '#toast.toast-error', 'Not now.', 'the failure of the page that was left');
  await until('the decision can be sent again', () => allow.isEnabled(), 15000);

  // Its success closes the prompt without a second decision.
  await leaveWhileSending();
  await sendAnswer();
  await until('the answered prompt leaves', async () => !await exists(page, '.permission-card'), 15000);
  check(fx.count(answer) === 2, `the decision was sent ${fx.count(answer)} times`);

  // The page can open again with a read that began before the answer arrived.
  fx.live.pending_permission = permissionPrompt('two', JSON.stringify({ command: 'echo two' }));
  await until('another prompt', () => allow.isEnabled().catch(() => false), 15000);
  fx.fail.set(answer, { mode: 'hold', times: 1 });
  await allow.press('Enter');
  await until('the next decision is on its way', () => fx.held.length === 1);
  await page.goBack();
  await card.waitFor();
  await holdResponse(page, '/api/history');
  await card.click();
  await waitForHeldResponse(page);
  await sendAnswer();
  await until('only the held read is left', () => page.evaluate(() => window.__yinzOpen === 1));
  await nextFrame(page);
  await releaseResponse(page);
  await textUntil(page, '#timeline', 'Decision submitted.', 'an answered prompt that an older read lists');
  check(!await exists(page, '.permission-card'), 'an answered prompt could be answered again');
  await until('the second prompt leaves', async () => !(await textOf(page, '#timeline'))?.includes('Decision submitted.'), 15000);
  check(fx.count(answer) === 3, `the decisions were sent ${fx.count(answer)} times`);
}

async function everydayUndecidedTab(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 700 } });
  fx.rows = [row(fx, AGENT_ID, 'waiting')];
  await openDetail(page);
  await openList(page);
  // The Timeline read above is cached, but this agent needs its terminal.
  await holdResponse(page, '/api/history');
  await page.locator(`${cardSelector(AGENT_ID)} .agent-open-area`).click();
  await waitForHeldResponse(page);
  await nextFrame(page);
  check(!await exists(page, '#timeline [data-key]'), 'a Timeline that Term replaces was shown');
  await releaseResponse(page);
  await until('the terminal opens', () => exists(page, '#tab-term[aria-selected="true"]'));
  await terminalFits(page);

  // A failed read shows what is known.
  await page.goBack();
  await page.locator(cardSelector(AGENT_ID)).waitFor();
  fx.fail.set('/api/history', { mode: 'reply', times: Infinity, status: 503, body: { error: { code: 'unavailable', message: 'Not now.' } } });
  await page.locator(`${cardSelector(AGENT_ID)} .agent-open-area`).click();
  await until('the cached Timeline', () => exists(page, '#timeline [data-key]'));

  // An agent that returns does not take away the Timeline of a reader.
  const gone = await open({ viewport: { width: 390, height: 700 } });
  gone.fx.gone = true;
  await openApp(gone.page, detailHash().replace('&tab=timeline', ''));
  await until('a gone agent', () => exists(gone.page, '#banner-agent-gone'));
  await gone.page.mouse.move(195, 400);
  await gone.page.mouse.wheel(0, -200);
  gone.fx.gone = false;
  await until('the agent returns', async () => !await exists(gone.page, '#banner-agent-gone'), 15000);
  await nextFrame(gone.page);
  check(await exists(gone.page, '#tab-timeline[aria-selected="true"]'), 'a returning agent replaced the Timeline');
}

async function everydayReopenedPeer(open) {
  const { page, fx } = await open({ viewport: { width: 390, height: 700 } });
  const peer = row(fx, 'live:peer:9', 'waiting', { session: 'peer', current_session: false, detail_id: peerSelector('a'),
    tab_group_session: 'peer', tab_group: { id: 3, name: 'Reviews' }, title: 'Peer agent' });
  fx.rows = [row(fx, 'live:dev:8', 'idle'), peer];
  await openList(page);
  const opened = async (what) => until(what, async () => decodeURIComponent(hashOf(page)).startsWith(`#/a/${peer.detail_id}?`) && await page.locator('#composer-input').isEnabled().catch(() => false));
  await page.locator('.waiting-row').click();
  await opened('the waiting row opens the peer');
  fx.fail.set('/api/agent/prompt', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } } });
  await page.locator('#composer-input').fill('Carry on');
  await page.click('#composer-send');
  await textUntil(page, '.detail-page .banners', 'The peer could not be verified', 'the peer is refused');
  await page.goBack();
  await page.locator('.waiting-row').click();
  await opened('opening the peer again asks for it again');
  check(!(await textOf(page, '.detail-page .banners') ?? '').includes('could not be verified'), 'the peer stayed refused');
}

async function everydayFocusAfterActions(open) {
  // A narrow window with a mouse and keyboard keeps typing after Send.
  const { page, fx } = await open({ viewport: { width: 900, height: 700 } });
  await openDetail(page);
  await page.locator('#composer-input').fill('Carry on');
  await page.locator('#composer-send').press('Enter');
  await until('the prompt was sent', () => fx.count('/api/agent/prompt') === 1);
  await until('the prompt box has the focus', async () => await activeId(page) === 'composer-input');

  // Closing an agent that a link opened directly leaves the focus on the list.
  const phone = await open({ viewport: { width: 390, height: 700 } });
  phone.fx.rows = [row(phone.fx, AGENT_ID, 'idle'), row(phone.fx, 'live:dev:8', 'idle')];
  await openDetail(phone.page);
  await phone.page.click('#overflow-button');
  await phone.page.click('#action-close');
  await phone.page.locator('#sheet-close-agent').getByRole('button', { name: 'Close agent', exact: true }).click();
  await until('the list after Close', async () => await exists(phone.page, cardSelector('live:dev:8')) && !await exists(phone.page, '.detail-page'));
  await until('the list has the focus', () => phone.page.evaluate(() => !!document.activeElement.closest('.list-page')));
}

async function everydayTerminalReader(open) {
  const { page, fx } = await open({ viewport: { width: 1000, height: 700 } });
  fx.termStream = true;
  fx.termRows = 160;
  await openApp(page, detailHash('run-7', 'term'));
  await terminalFits(page);
  await until('the terminal starts at the end', () => termPinned(page));
  const scroll = page.locator('.screen-scroll');
  const position = () => scroll.evaluate((el) => el.scrollTop);
  await scroll.evaluate((el) => { el.scrollTop = 400; });
  await nextFrame(page);
  const reading = await position();
  const [socket] = fx.sockets;
  // Agents clear the pane and draw it again.
  pushTermLine(socket, '\x1b[2J\x1b[HCleared');
  await textUntil(page, '.xterm-rows', 'Cleared', 'a cleared pane');
  await until('a shorter pane', async () => await position() < reading);
  pushTermLine(socket, '\x1b[160;1HDrawn again');
  await textUntil(page, '.xterm-rows', 'Drawn again', 'a pane drawn again');
  await until('the reader returns to the same place', async () => Math.abs(await position() - reading) <= 2);
  await page.locator('.xterm-helper-textarea').focus();
  await page.keyboard.type('y');
  await until('typing returns to the end', () => termPinned(page));
  for (const press of [() => page.keyboard.press('Escape'), () => page.locator('.screen-keys .quick-key').first().click()]) {
    await scroll.evaluate((el) => { el.scrollTop = 400; });
    await nextFrame(page);
    await press();
    await until('a special key returns to the end', () => termPinned(page));
  }

  // A shorter output leaves the reader at its end. Scrolling down there means to stay.
  await scroll.evaluate((el) => { el.scrollTop = 400; });
  await nextFrame(page);
  pushTermLine(socket, '\x1b[2J\x1b[HCleared again');
  await until('a shorter pane again', async () => await position() < 400);
  await scroll.hover();
  await page.mouse.wheel(0, 200);
  await nextFrame(page);
  pushTermLine(socket, '\x1b[160;1HGrown again');
  await textUntil(page, '.xterm-rows', 'Grown again', 'a longer pane again');
  await until('the end stays in view', () => termPinned(page));

  // A full-screen program gets the wheel as arrow keys, which is not typing.
  pushTermLine(socket, '\x1b[?1049h\x1b[160;1HFull screen');
  await textUntil(page, '.xterm-rows', 'Full screen', 'a full-screen program');
  await scroll.evaluate((el) => { el.scrollTop = 400; });
  await nextFrame(page);
  const inputs = socket.inputs.length;
  await page.mouse.wheel(0, -300);
  await until('the wheel reaches the program', () => socket.inputs.length > inputs);
  await nextFrame(page);
  check(await position() <= 400, 'the wheel threw the panel to its end');
  pushTermLine(socket, '\x1b[?1049l');

  // On its side, a phone keeps both the prompt box and the way to the answer.
  fx.live = { run: 'run-7', pending_question: paletteQuestion('one') };
  await page.setViewportSize({ width: 667, height: 375 });
  await page.locator('#answer-in-timeline').waitFor();
  await until('the prompt box stays on screen', () => page.evaluate(() => {
    const inside = (id) => { const r = document.getElementById(id).getBoundingClientRect(); return r.height > 0 && r.top >= 0 && r.bottom <= innerHeight + 1; };
    return inside('composer-input') && inside('answer-in-timeline');
  }));
  await desktopCheck(page, 'a terminal question on a landscape phone');
  for (const width of [720, 740, 844, 667]) {
    await page.setViewportSize({ width, height: 360 });
    await nextFrame(page);
    check(await page.evaluate(() => {
      const button = document.getElementById('answer-in-timeline').getBoundingClientRect();
      return [...document.querySelectorAll('.screen-feedback :is(button, a, p)')].every((el) => {
        const r = el.getBoundingClientRect();
        return r.right <= button.left || r.left >= button.right || r.bottom <= button.top || r.top >= button.bottom;
      });
    }), `the answer button covers the terminal's status at ${width}px`);
  }
  await page.click('#answer-in-timeline');
  await until('the question opens', () => exists(page, '.question-form'));
}

async function everydayStartMemory(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  fx.rows = [row(fx, 'live:dev:30', 'idle')];
  await openList(page);
  const form = page.locator('#detail-inspector');
  const values = async () => [await form.getByLabel('Provider').inputValue(), await form.getByLabel('Project').inputValue(), await form.getByLabel('Worktree').inputValue()].join();
  const reopen = async (what) => {
    await page.click('#start-agent');
    await until(`${what}: the form`, () => form.getByLabel('Provider').isVisible());
    // Before the choices load, the selects are empty whatever the form kept.
    await formIdle(page, '#detail-inspector', what);
  };
  // This sign-in is not remembered, so neither are its choices.
  const memory = () => page.evaluate(() => localStorage.getItem('yinz.web.v1.last-start') ?? sessionStorage.getItem('yinz.web.v1.last-start'));
  await reopen('first');
  check(await form.getByLabel('Provider').inputValue() === '' && await form.getByLabel('Project').inputValue() === '', 'a first form was filled in');
  await until('the first field takes the focus', () => isFocused(form.getByLabel('Provider')));

  // Leaving keeps the edits. Cancel drops them.
  await form.getByLabel('Provider').selectOption('muse');
  await page.keyboard.press('Escape');
  await until('Escape leaves the form', async () => !await form.getByLabel('Provider').isVisible().catch(() => false));
  await reopen('after Escape');
  await until('Escape kept the edit', async () => await form.getByLabel('Provider').inputValue() === 'muse');
  // So does a window that becomes a phone's width and back.
  await page.setViewportSize({ width: 390, height: 800 });
  await until('a phone width', async () => !await exists(page, '#detail-inspector'));
  await page.setViewportSize({ width: 1280, height: 800 });
  await until('a resize kept the edit', async () => await form.getByLabel('Provider').isVisible().catch(() => false)
    && await form.getByLabel('Provider').inputValue() === 'muse');
  await form.getByRole('button', { name: 'Cancel' }).click();
  await reopen('after Cancel');
  check(await form.getByLabel('Provider').inputValue() === '', 'Cancel kept the edit');

  // A rejected launch is not remembered. A confirmed one is, without a branch or prompt.
  await fillStart(form);
  fx.fail.set('/api/agent/launch', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'launch_rejected', message: 'No room.' } } });
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await textUntil(page, '#detail-inspector [role=alert]', 'No room.', 'the rejection');
  check(await memory() === null, 'a rejected launch was remembered');
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await textUntil(page, '.banner', 'Waiting for codex', 'the confirmed launch');
  check(await memory() === JSON.stringify({ kind: 'codex', project: 'Review', path: '/review' }), `remembered ${await memory()}`);
  fx.live = { title: 'Started' };
  fx.rows = [...fx.rows, row(fx, AGENT_ID, 'idle')];
  await until('the launched agent opens', async () => hashOf(page).includes(encodeURIComponent(AGENT_ID)));
  await reopen('after a launch');
  await until('the form recalls the last start', async () => await values() === 'codex,Review,/review');
  check(fx.count('/api/agent/launch') === 2, 'recalling the choices launched an agent');
  await form.getByRole('button', { name: 'Cancel' }).click();

  // A launch rejected while a phone's width hides its form shows the error once it is back.
  await reopen('for a rejected launch');
  await fillStart(form);
  fx.fail.set('/api/agent/launch', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'launch_rejected', message: 'No room.' } } });
  await holdResponse(page, '/api/agent/launch');
  await form.getByRole('button', { name: 'Start agent', exact: true }).click();
  await waitForHeldResponse(page);
  await page.setViewportSize({ width: 390, height: 800 });
  await until('a phone width hides the form', async () => !await exists(page, '#detail-inspector'));
  await releaseResponse(page);
  await textUntil(page, '#toast', 'No room.', 'the rejection of a hidden form');
  await page.setViewportSize({ width: 1280, height: 800 });
  await textUntil(page, '#detail-inspector [role=alert]', 'No room.', 'the returning form shows the rejection');
  // The selects show nothing until the returning form has read its choices again.
  await until('the returning form kept the rejected fields', async () => await values() === 'codex,Review,/review');
  await form.getByRole('button', { name: 'Cancel' }).click();

  // A project that no longer exists is not chosen.
  fx.launchProject = 'Replacement';
  await page.reload();
  await until('the reloaded app', () => exists(page, '#start-agent'), NAVIGATION_TIMEOUT);
  await reopen('after the project left');
  await until('the provider is recalled without the project', async () => await form.getByLabel('Provider').inputValue() === 'codex'
    && await form.getByLabel('Project').inputValue() === '');
}

async function everydayFailureToast(open) {
  const { page, context, fx } = await open({ viewport: { width: 1280, height: 800 }, clock: true });
  await openDetail(page);
  fx.fail.set('/api/agent/focus', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'unavailable', message: 'The pane is busy.' } } });
  await pauseClock(context, page);
  await page.click('#toolbar-focus');
  await textUntil(page, '#toast', 'The pane is busy.', 'the failure');
  check(await page.locator('#toast.toast-error').count() === 1, 'a failure looks like a success');
  await context.clock.runFor(8000);
  check((await textOf(page, '#toast') ?? '').includes('The pane is busy.'), 'the failure left as soon as a success would');
  await page.locator('#composer-input').focus();
  await page.click('#toast');
  check(await activeId(page) === 'composer-input', 'dismissing a failure took the focus');
  await until('a press dismisses the failure', async () => !(await textOf(page, '#toast') ?? '').includes('The pane is busy.'));
  fx.fail.set('/api/agent/focus', { mode: 'reply', times: 1, status: 409, body: { error: { code: 'unavailable', message: 'The pane is busy.' } } });
  await page.click('#toolbar-focus');
  await textUntil(page, '#toast', 'The pane is busy.', 'the next failure');
  await context.clock.runFor(17000);
  await until('the failure leaves in the end', async () => !(await textOf(page, '#toast') ?? '').includes('The pane is busy.'));
  await page.click('#toolbar-focus');
  await until('a success', async () => !!(await textOf(page, '#toast')));
  check(await page.locator('#toast.toast-error').count() === 0, 'a success looks like a failure');
  await context.clock.runFor(8000);
  await until('the success leaves sooner', async () => !await textOf(page, '#toast'));
}

/** Answer history reads with the fixture's page after `edit` has changed it. */
async function editHistory(page, fx, edit) {
  await page.route((u) => u.origin === ORIGIN && u.pathname === '/api/history', (route) => {
    const query = new URL(route.request().url()).searchParams;
    fx.log.push({ method: 'GET', path: '/api/history', query, body: null });
    const reply = history(fx, query);
    edit(reply, query);
    return route.fulfill({ status: 200, json: reply });
  });
}

/** A full message as web_render::reader writes it. */
const fullMessage = (paragraphs, kind = 'message') =>
  `<article class="reader"><h2>${kind}</h2><div class="markdown">${paragraphs.map((text) => `<p>${esc(text)}</p>`).join('\n')}</div></article>`;
const LONG_MESSAGE = fullMessage(Array.from({ length: 30 }, (_, i) => `Part ${i + 1}. ${FILLER}`));

/** Where a message is in Timeline's view, and the button that opens it in place. */
const messagePlace = (page, key = 'e44') => page.evaluate((key) => {
  const view = document.getElementById('timeline').getBoundingClientRect();
  const item = document.querySelector(`#timeline [data-key="${key}"]`);
  const button = item.querySelector('.event-expand');
  const box = button?.getBoundingClientRect();
  return { top: item.getBoundingClientRect().top - view.top, height: item.offsetHeight, view: view.height,
    buttons: [...item.querySelectorAll('.link-button')].map((el) => el.textContent).join(),
    button: box ? box.top - view.top : null, width: box?.width, label: button?.textContent, busy: button?.getAttribute('aria-busy') ?? null,
    focused: !!button && document.activeElement === button, alert: item.querySelector('[role="alert"]')?.textContent ?? null };
}, key);
const messageLabel = (page, label, key) => until(`the message offers “${label}”`, async () => (await messagePlace(page, key)).label === label);

async function desktopPolishOpenInPlace(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  fx.readerHtml = LONG_MESSAGE;
  await openDetail(page);
  await until('timeline pinned', async () => (await scrollState(page)).atBottom);
  const button = page.locator('#timeline [data-key="e44"] .event-expand');
  const before = await messagePlace(page);
  check(before.buttons === 'Show the full message,Open in Reader', `a shortened message offers ${before.buttons}`);

  // The pressed button shows its progress in place. Pressing it again asks for nothing more.
  fx.fail.set('/api/event', { mode: 'hold', times: 1 });
  await button.click();
  await until('the full message is on its way', () => fx.held.length === 1);
  await button.click({ force: true });
  await page.keyboard.press('Enter');
  await nextFrame(page);
  const loading = await messagePlace(page);
  check(loading.busy === 'true' && loading.label === before.label && loading.width === before.width && loading.button === before.button,
    `loading changed the button: ${JSON.stringify([before, loading])}`);
  check(fx.count('/api/event') === 1, 'pressing the button again sent another request');
  const [status, json] = fixtureReply(fx, fx.log.findLast((entry) => entry.path === '/api/event'));
  await fx.held.shift().fulfill({ status, json });
  await messageLabel(page, 'Show less');
  const opened = await messagePlace(page);
  check(Math.abs(opened.top - before.top) <= 1 && opened.height > before.height + 500 && opened.busy === null && opened.focused,
    `opening moved the reader or lost the focus: ${JSON.stringify([before, opened])}`);
  check(await page.locator('#timeline [data-key="e44"] .event-body').evaluate((el) => el.textContent.includes('Part 30.')
    && !el.querySelector('h2').getClientRects().length), 'the message is not whole, or repeats its heading');
  check(await exists(page, '#inspector-tab-info[aria-selected="true"]') && !await exists(page, '.timeline-item-active'), 'opening in place used the Reader');
  await detailContrast(page, 'an opened message');
  await desktopCheck(page, 'an opened message');

  // Polls and new messages leave the reader in place, which is no longer the end. These
  // fill more than a screen, so the end of the timeline does not hold what follows still.
  await waitPolls(page, fx);
  fx.latest = 60;
  await page.locator('#timeline-new').waitFor();
  check(Math.abs((await messagePlace(page)).top - before.top) <= 1, 'a new message moved the reader of an opened one');

  // Show less, at the end of a message that starts above the view, stays under the pointer.
  await button.scrollIntoViewIfNeeded();
  await page.evaluate(() => { document.getElementById('timeline').scrollTop += 40; });
  await nextFrame(page);
  const end = await messagePlace(page);
  check(end.top < 0 && (await scrollState(page)).bottomGap > 500, 'the opened message does not fill the view, or nothing follows it');
  await button.click();
  await messageLabel(page, 'Show the full message');
  const closed = await messagePlace(page);
  check(Math.abs(closed.button - end.button) <= 2 && Math.abs(closed.height - before.height) <= 1 && closed.focused,
    `closing moved the button: ${JSON.stringify([end, closed])}`);
  await waitPolls(page, fx);
  check(Math.abs((await messagePlace(page)).button - end.button) <= 2, 'a poll moved the closed message');

  // A keyboard opens and closes it where it is, without reading it again.
  await page.keyboard.press('Enter');
  await messageLabel(page, 'Show less');
  check((await messagePlace(page)).button > closed.view, 'the opened message ends in view');
  await page.keyboard.press('Enter');
  await messageLabel(page, 'Show the full message');
  const again = await messagePlace(page);
  check(Math.abs(again.button - closed.button) <= 2 && again.focused, `the keyboard moved the reader: ${JSON.stringify([closed, again])}`);
  // Closed from its middle, with both ends out of view, it leaves the focused button in view.
  await page.keyboard.press('Enter');
  await messageLabel(page, 'Show less');
  await page.evaluate(() => { document.getElementById('timeline').scrollTop += 600; });
  await nextFrame(page);
  const middle = await messagePlace(page);
  check(middle.top < 0 && middle.button > middle.view + 100, `the view is not in the middle of the message: ${JSON.stringify(middle)}`);
  await page.keyboard.press('Enter');
  await messageLabel(page, 'Show the full message');
  const shut = await messagePlace(page);
  check(shut.focused && shut.button >= 0 && shut.button <= shut.view - 20, `closing from the middle hid the button: ${JSON.stringify([middle, shut])}`);
  check(fx.count('/api/event') === 1, 'an opened message was read again');

  await page.locator('#timeline [data-key="e44"] .event-read').click();
  await inspectorReaderReady(page, 'Part 30.', 'Open in Reader opens the Reader');
}

async function desktopPolishOpenInPlaceEnds(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  fx.readerHtml = LONG_MESSAGE;
  let archive = 'kept';
  await editHistory(page, fx, (reply) => {
    // The new run has a shortened message with the same revision.
    if (reply.run === 'run-7b') Object.assign(reply.events.at(-1) ?? {}, { revision: 44, truncated: true, request: { op: 'event', run: 'run-7b', revision: 44 } });
    if (archive === 'gone') Object.assign(reply, { events: [], navigation: {}, status: 'No recorded history' });
  });
  await openDetail(page);
  await until('timeline pinned', async () => (await scrollState(page)).atBottom);
  const button = page.locator('#timeline [data-key="e44"] .event-expand');

  // A failure is shown in the message, above the button that tries again.
  fx.fail.set('/api/event', { mode: 'reply', times: 1, status: 503, body: { error: { code: 'unavailable', message: 'The store is busy.' } } });
  await button.click();
  await until('the failure is in the message', async () => (await messagePlace(page)).alert === 'Could not load the full message: The store is busy.');
  const failed = await messagePlace(page);
  check(failed.label === 'Show the full message' && failed.busy === null && failed.focused && failed.button < failed.view - 40,
    `a failure left no button for another try: ${JSON.stringify(failed)}`);
  await button.click();
  await messageLabel(page, 'Show less');
  const opened = await messagePlace(page);
  check(opened.alert === null && fx.count('/api/event') === 2, 'the second try kept the failure or read twice');

  // Another view of the same agent keeps the message open and the reader in place.
  await page.click('#tab-term');
  await page.locator('#panel-term').waitFor();
  await page.click('#tab-timeline');
  await page.locator('#panel-timeline').waitFor();
  await nextFrame(page);
  const back = await messagePlace(page);
  check(back.label === 'Show less' && Math.abs(back.top - opened.top) <= 2, `Term closed or moved the message: ${JSON.stringify([opened, back])}`);
  // Narrower windows read long messages in the Reader only.
  await page.setViewportSize({ width: 1024, height: 768 });
  await until('the drawer tier offers only the Reader', async () => (await messagePlace(page)).buttons === 'Read the full message');
  check(!((await textOf(page, '#timeline [data-key="e44"]')) ?? '').includes('Part 30.'), 'the drawer tier shows the full message');
  await page.setViewportSize({ width: 1280, height: 800 });
  await messageLabel(page, 'Show less');

  // The same revision of a rebuilt archive, or of the agent's next run, is another message.
  archive = 'gone';
  await until('the archive is gone', async () => !await exists(page, '#timeline [data-key="e44"]'));
  archive = 'kept';
  await until('the archive returns', () => exists(page, '#timeline [data-key="e44"]'));
  check((await messagePlace(page)).label === 'Show the full message', 'a rebuilt archive shows an earlier full message');
  await button.click();
  await messageLabel(page, 'Show less');
  fx.retargetRun = true;
  await textUntil(page, '#timeline', 'Retargeted run message 3', 'the agent moves to a new run');
  check((await messagePlace(page)).label === 'Show the full message', 'the new run shows the full message of the last one');

  // Opening another agent cancels the read.
  fx.retargetRun = false;
  fx.fail.set('/api/event', { mode: 'hold', times: 1 });
  await button.click();
  await until('another read is on its way', () => fx.held.length === 1);
  await page.evaluate((hash) => { location.hash = hash; }, detailHash('run-8', 'timeline', 'live:dev:8'));
  // Sooner than the read's own time limit would.
  const held = fx.held.shift();
  await until('leaving cancels the read', () => /NS_BINDING_ABORTED/.test(held.request().failure()?.errorText || ''), 3000);
}

/** Markdown as the server renders it (yinz-tile-markdown/src/html.rs): a line break in a paragraph is a newline. */
async function desktopPolishPromptLines(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const lines = '<div class="markdown"><p>rebase on main\nrerun the attach suite\ntell me the numbers</p></div>';
  await editHistory(page, fx, (reply) => {
    for (const event of reply.events) if (event.revision === 45) Object.assign(event, { truncated: true, html: lines });
  });
  fx.readerHtml = `<article class="reader"><h2>prompt</h2>${lines}</article>`;
  await openDetail(page);
  for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 800 });
    await nextFrame(page);
    const got = await page.evaluate(() => {
      // The app inserts server HTML; these stand in for it in a prompt and in a reply.
      const samples = {
        paragraph: '<p>one\ntwo\nthree</p>', tight: '<ul>\n<li>one\ntwo</li>\n</ul>', hard: '<p>one<br />\ntwo</p>', quote: '<blockquote>\n<p>one\ntwo</p>\n</blockquote>',
        loose: '<ol>\n<li>\n<p>one</p>\n</li>\n<li>\n<p>two</p>\n</li>\n</ol>', nested: '<ul>\n<li>one\n<ul>\n<li>two</li>\n</ul>\n</li>\n</ul>',
        code: '<ol>\n<li>\n<p>one</p>\n<pre><code>two\n</code></pre>\n</li>\n</ol>', table: '<ul>\n<li><div class="table-wrap"><table>\n<tbody>\n<tr><td>one</td></tr>\n</tbody>\n</table></div>\n</li>\n</ul>',
      };
      const bodies = ['prompt', 'message'].map((kind) => [...document.querySelectorAll(`#timeline .kind-${kind} .event-body`)].at(-2));
      const line = parseFloat(getComputedStyle(bodies[0]).lineHeight);
      return Object.fromEntries(Object.entries(samples).map(([name, html]) => [name, bodies.map((body) => {
        body.innerHTML = `<div class="markdown">${html}</div>`;
        return Math.round(body.firstChild.getBoundingClientRect().height / line * 10) / 10;
      })]));
    });
    const same = ([prompt, reply]) => prompt === reply;
    check(got.paragraph.join() === '3,1' && got.tight.join() === '2,1' && got.quote.join() === '2,1' && got.hard.join() === '2,2',
      `line breaks at ${width}px, prompt then reply: ${JSON.stringify(got)}`);
    check(same(got.loose) && same(got.nested) && same(got.code) && same(got.table), `blank lines in a prompt's lists at ${width}px: ${JSON.stringify(got)}`);
  }

  // The Reader keeps the lines of a prompt too.
  await page.setViewportSize({ width: 1280, height: 800 });
  // Their style, because the text also wraps at this width.
  const text = '#inspector-panel-reader .reader-body p';
  await page.locator('#timeline [data-key="e45"] .event-read').click();
  await inspectorReaderReady(page, 'rerun the attach suite', 'the prompt in the Reader');
  check((await styleOf(page, text, 'whiteSpace'))[0] === 'pre-line', 'the Reader joins the lines of a prompt');
  await page.locator('#timeline [data-key="e44"] .event-read').click();
  await until('a reply in the Reader', async () => (await textOf(page, '#inspector-reader-heading')).startsWith('Agent') && await exists(page, text));
  check((await styleOf(page, text, 'whiteSpace'))[0] === 'normal', 'the Reader breaks the lines of a reply');
}

async function desktopPolishColumn(open) {
  const { page, fx } = await open({ viewport: { width: 1920, height: 1080 } });
  const code = `<pre><code>${'let wide = "a line of code"; '.repeat(8)}\n</code></pre>`;
  await editHistory(page, fx, (reply) => {
    for (const event of reply.events) if (event.kind !== 'tools') event.html = `<div class="markdown"><h2>Title</h2>\n<p>${esc(FILLER.repeat(4))}</p>\n${event.kind === 'prompt' ? '' : code}</div>`;
  });
  fx.live = { run: 'run-7', pending_question: paletteQuestion('one') };
  await openDetail(page);
  const measure = () => page.evaluate(() => {
    const box = (el) => el.getBoundingClientRect();
    const timeline = document.getElementById('timeline');
    const style = getComputedStyle(timeline);
    const [reply, prompt] = ['message', 'prompt'].map((kind) => [...timeline.querySelectorAll(`.kind-${kind}`)].at(-1));
    // The width of "0" in the body's font, as the ch unit measures it.
    const probe = document.createElement('canvas').getContext('2d');
    probe.font = `16px ${getComputedStyle(document.body).fontFamily}`;
    const inner = (el) => box(el).width - parseFloat(getComputedStyle(el).paddingLeft) * 2 - 2;
    return { column: timeline.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight), reply: box(reply).width, inner: inner(reply),
      prose: box(reply.querySelector('p')).width / probe.measureText('0').width, code: box(reply.querySelector('pre')).width,
      prompt: box(prompt).width, end: box(reply).right - box(prompt).right, edge: getComputedStyle(prompt).borderRightWidth + getComputedStyle(prompt).borderRightColor };
  });
  for (const width of [1100, 1280, 1440, 1920]) {
    await page.setViewportSize({ width, height: 900 });
    await nextFrame(page);
    const got = await measure();
    const where = `${width}px: ${JSON.stringify(got)}`;
    check(Math.abs(got.reply - got.column) <= 1 && Math.abs(got.code - got.inner) <= 1, `a reply and its code do not fill the column at ${where}`);
    check(got.prose <= 88.5 && (width !== 1920 || got.code > got.prose * 8 + 100), `prose lines are too long at ${where}`);
    check(got.prompt <= got.column * 0.8 + 1 && Math.abs(got.end) <= 1 && !got.edge.includes('57, 255, 20'), `a prompt is not a narrower message at the right at ${where}`);
    await desktopCheck(page, `the reading column at ${width}px`);
  }

  // Split gives Term more of the room, and keeps Timeline wide enough to answer in.
  await setInspector(page, false);
  await selectSplit(page, 'Split');
  for (const [width, ratio] of [[1440, 1.5], [1280, 1.5], [1100, null]]) {
    await page.setViewportSize({ width, height: 800 });
    await setInspector(page, false);
    await until(`Split at ${width}px`, () => exists(page, '#panel-split'));
    await nextFrame(page);
    const panes = await paneWidths(page);
    check(panes.timeline >= 360 && panes.term > panes.timeline && panes.timeline + panes.term <= panes.panel + 1
      && (ratio === null || Math.abs(panes.timeline * ratio - panes.term) <= 2), `Split at ${width}px: ${JSON.stringify(panes)}`);
    await desktopCheck(page, `Split with a question at ${width}px`);
  }
  await page.click('#tab-timeline');
  await page.setViewportSize({ width: 1024, height: 768 });
  await until('the drawer tier keeps its message width', async () => {
    const got = await measure();
    return Math.abs(got.reply - got.column * 0.8) <= 1;
  });
}

const dayDividers = (page) => page.locator('#timeline .timeline-day').allTextContents().then((days) => days.join());

async function desktopPolishDays(open) {
  const { page, context, fx } = await open({ viewport: { width: 1280, height: 800 }, clock: true });
  const day = 86400000;
  // Half a minute before midnight, tomorrow, so that the clock only moves forward.
  const midnight = Math.ceil(Date.now() / day) * day + day;
  await editHistory(page, fx, (reply) => {
    for (const event of reply.events) {
      if (event.revision > 45) continue;
      // 1 to 24 are three days old, 25 to 35 two, 36 to 43 one, and the rest is of today.
      const [ago, time] = event.revision < 25 ? [3, event.revision] : event.revision < 36 ? [2, event.revision] : event.revision < 44 ? [1, event.revision] : [0, event.revision];
      event.created_at_ms = midnight - day - ago * day + 9 * 3600000 + time * 60000;
      event.time = event.revision === 40 ? 'Time unavailable' : serverTime(event.created_at_ms);
      if (event.revision === 43) event.html = '<p>Read <a href="https://example.com/" target="_blank" rel="noopener noreferrer">the notes</a>.</p>';
    }
    if (reply.navigation.earlier) reply.navigation.earlier.before.created_at_ms = 1;
  });
  await openDetail(page);
  await context.clock.pauseAt(midnight - 30000);
  await refreshFixture(page, fx, '/api/history');
  const date = (ago) => new Date(midnight - day - ago * day).toLocaleDateString('en-US', { timeZone: 'UTC', weekday: 'short', month: 'short', day: 'numeric',
    year: new Date(midnight - day - ago * day).getUTCFullYear() === new Date(midnight - day).getUTCFullYear() ? undefined : 'numeric' });
  await until('one divider for each day', async () => await dayDividers(page) === `${date(3)},${date(2)},Yesterday,Today`);
  const order = () => page.evaluate(() => [...document.querySelectorAll('#timeline > :is(.timeline-day, [data-key])')].map((el) => el.dataset.key ?? el.textContent));
  check((await order()).join().includes(`e24,${date(2)},e25`) && (await order()).join().includes('e43,Today,e44'), `dividers are out of place: ${await order()}`);

  // Each message shows its time, with the whole date on hover and in the tools group's name.
  const shown = (key) => page.locator(`#timeline [data-key="${key}"] .event-time`).evaluate((el) => [el.textContent, el.title]);
  const full = serverTime(midnight - day + 9 * 3600000 + 44 * 60000);
  check((await shown('e44')).join('|') === `9:44am|${full}` && full.endsWith(', 9:44am'), `a message shows ${await shown('e44')}`);
  check((await shown('e40')).join('|') === 'Time unavailable|', `an unknown time shows ${await shown('e40')}`);
  const tools = page.locator('#timeline .tools-group');
  check(await tools.getAttribute('aria-label') === `Show 3 tool calls from ${serverTime(midnight - 3 * day + 9 * 3600000 + 30 * 60000)}` && !/\d{4}/.test(await tools.textContent()),
    `the tools group is named ${await tools.getAttribute('aria-label')}`);

  // Older messages of the same day go under its divider. What is on the page stays: its
  // elements, the focus in one of them and the selected text.
  await page.evaluate(() => {
    window.__items = [...document.querySelectorAll('#timeline [data-key]')];
    window.__days = [...document.querySelectorAll('.timeline-day')];
    const link = document.querySelector('#timeline [data-key="e43"] a');
    link.focus();
    getSelection().selectAllChildren(link);
  });
  await domClick(page, '#timeline-earlier');
  await until('earlier messages', async () => { await context.clock.runFor(20); return exists(page, '#timeline [data-key="e1"]'); });
  const kept = await page.evaluate(() => ({ items: window.__items.length, connected: window.__items.filter((el) => el.isConnected && el === document.querySelector(`#timeline [data-key="${el.dataset.key}"]`)).length,
    days: window.__days.every((el) => el.isConnected), focus: document.activeElement.textContent, selection: String(getSelection()) }));
  check(kept.days && kept.items === 26 && kept.connected === 26 && kept.focus === 'the notes' && kept.selection === 'the notes', `Load earlier replaced messages: ${JSON.stringify(kept)}`);
  check(await dayDividers(page) === `${date(3)},${date(2)},Yesterday,Today` && (await order())[0] === date(3) && (await order())[1] === 'e1', `after Load earlier: ${(await order()).slice(0, 4)}`);

  // At midnight the same dividers get other names.
  await context.clock.runFor(31000);
  await until('the names change at midnight', async () => await dayDividers(page) === `${date(3)},${date(2)},${date(1)},Yesterday`);
  check(await page.evaluate(() => window.__days.every((el) => el.isConnected) && window.__items.every((el) => el.isConnected)), 'midnight replaced the timeline');
  await context.clock.resume();
  await page.locator('#timeline [data-key="e44"] .event-read').click();
  await textUntil(page, '#inspector-reader-heading', `Agent · ${full}`, 'the Reader keeps the whole date');
  await detailContrast(page, 'day dividers');
  await page.setViewportSize({ width: 390, height: 800 });
  await desktopCheck(page, 'day dividers at 390px');
}

async function desktopPolishJumpToRequest(open) {
  const answer = '/api/agent/question/answer';
  // From above the card, and from the top of a plan that is taller than the Timeline.
  for (const { jump, permission, name, top } of [
    { jump: '#timeline-answer', permission: permissionPrompt('one', '{"command":"ls"}'), name: 'Allow once', top: () => 0 },
    { jump: '#timeline-latest', permission: { token: 'plan', permission: { kind: 'plan', plan: Array.from({ length: 60 }, (_, i) => `Step ${i + 1}`).join('\n') } },
      name: 'Approve plan in Manual mode', top: () => document.querySelector('.permission-card').offsetTop },
  ]) {
    const { page, context, fx } = await open({ viewport: { width: 1280, height: 480 }, clock: true });
    fx.live = { run: 'run-7', ref: { ...REF7, kind: 'claude' }, state: 'waiting', pending_permission: permission };
    await openDetail(page);
    const allow = page.getByRole('button', { name });
    await until('the request is ready', async () => await exists(page, '.permission-card') && await allow.getAttribute('aria-disabled') === null);
    const at = await page.evaluate(top);
    await page.evaluate((y) => { document.getElementById('timeline').scrollTop = y; }, at);
    await page.locator(jump).waitFor();
    await pauseClock(context, page);
    await page.click(jump);
    await allow.click({ force: true });
    await context.clock.runFor(100);
    check(fx.count(answer) === 0, `the second click on ${jump} answered the request`);
    await context.clock.runFor(1000);
    await allow.click();
    await until('a later click answers', () => fx.count(answer) === 1);
    await context.close();
  }

  // Answers kept from an earlier look leave Submit ready when the form comes back.
  const { page, context, fx } = await open({ viewport: { width: 1280, height: 480 }, clock: true });
  fx.live = { run: 'run-7', pending_question: { token: 'kept', questions: [
    { id: 'suites', header: 'Suites', question: 'Which suites?', multiple: false, custom: false, options: [{ label: 'Unit' }, { label: 'Browser' }] }] } };
  await openDetail(page);
  const submit = page.getByRole('button', { name: 'Submit answers' });
  await page.getByRole('radio', { name: 'Unit' }).check();
  await until('the form is ready', async () => await submit.getAttribute('aria-disabled') === null);
  const early = 'This request just appeared. Read it, then press again.';
  const dropped = async (what) => {
    const { x, y, width, height } = await submit.boundingBox();
    await page.mouse.click(x + width / 2, y + height / 2);
    await context.clock.runFor(100);
    check(fx.count(answer) === 0, `a click just after ${what} submitted the answers`);
    check(await textOf(page, '.question-actions .permission-early') === early, `a click dropped after ${what} says nothing`);
    await desktopCheck(page, `a dropped Submit after ${what}`);
  };
  await page.evaluate(() => { document.getElementById('timeline').scrollTop = 0; });
  await page.locator('#timeline-answer').waitFor();
  await pauseClock(context, page);
  await page.click('#timeline-answer');
  await dropped('Needs your answer');
  await page.click('#tab-term');
  await page.click('#tab-timeline');
  await submit.waitFor();
  await dropped('the form came back');
  // The keyboard works at once.
  await submit.press('Enter');
  await until('the keyboard submits', () => fx.count(answer) === 1);
}

async function desktopPolishFreshRequest(open, width) {
  const { page, context, fx } = await open({ viewport: { width, height: 800 }, clock: true });
  const answer = '/api/agent/question/answer';
  const command = (token) => permissionPrompt(token, JSON.stringify({ command: `echo ${token}` }));
  fx.live = { run: 'run-7', ref: { ...REF7, kind: 'claude' }, pending_permission: command('one') };
  await openDetail(page);
  if (width === 1100) await selectSplit(page, 'the narrow Timeline of Split');
  const allow = page.getByRole('button', { name: 'Allow once' });
  const answers = () => fx.bodies(answer).map(({ submission }) => `${submission.token} ${submission.decision}`).join();
  await until('the first request is ready', async () => await exists(page, '.permission-card') && await allow.getAttribute('aria-disabled') === null);
  // Page time stands still, so what follows happens just after each request appears.
  await pauseClock(context, page);
  const appears = async (pending) => {
    fx.live.pending_permission = pending;
    await refreshFixture(page, fx, '/api/history');
    await textUntil(page, pending.permission.kind === 'plan' ? '.permission-card pre' : '.permission-command', pending.token, `the request ${pending.token}`);
  };
  const box = async () => { const { x, y } = await allow.boundingBox(); return { x: Math.round(x), y: Math.round(y) }; };
  const aim = await allow.boundingBox();
  const note = page.locator('.permission-early');
  await page.mouse.move(aim.x + 20, aim.y + 20);
  await appears(command('two'));
  const at = await box();
  check(Math.abs(at.x - aim.x) <= 1 && Math.abs(at.y - aim.y) <= 1, 'the requests do not share a place, so this checks nothing');
  check(await allow.getAttribute('aria-disabled') === 'true' && (await styleOf(page, '.permission-actions .button-primary', 'opacity', 'backgroundColor')).join() === `1,${ACCENT}`,
    'the new request looks unavailable');
  check(await note.textContent() === '', 'the note is there before a click');
  await page.mouse.down();
  await page.mouse.up();
  await context.clock.runFor(100);
  check(fx.count(answer) === 0, `a click meant for the request before it sent ${answers()}`);
  check(await note.textContent() === 'This request just appeared. Read it, then press again.' && await note.getAttribute('role') === 'status', 'a dropped click says nothing');
  check(await note.evaluate((el) => { const a = el.getBoundingClientRect(); const b = document.getElementById('timeline').getBoundingClientRect(); return a.top >= b.top && a.bottom <= b.bottom + 1; }),
    'the reason is out of view');
  if (width >= 1280) check((await box()).y === at.y, 'the reason moved the buttons');
  await desktopCheck(page, `a dropped click at ${width}px`);
  await context.clock.runFor(500);
  check(await allow.getAttribute('aria-disabled') === null && await textOf(page, '.permission-command') === 'echo two', 'the request did not settle');
  await allow.click();
  await until('a click on the settled request answers it', () => answers() === 'two allow');
  await context.clock.runFor(100);
  await until('the answer is confirmed', () => page.evaluate(() => window.__yinzOpen === 0));

  // A second click at the same place does not answer the request that follows, or a plan.
  await appears({ token: 'three', permission: { kind: 'plan', plan: 'Plan three' } });
  const plan = page.getByRole('button', { name: 'Approve plan in Manual mode' });
  const keep = page.getByRole('button', { name: 'Keep planning' });
  for (const button of [plan, keep]) {
    const { x, y } = await button.boundingBox();
    await page.mouse.click(x + 20, y + 20, { clickCount: 2 });
  }
  await context.clock.runFor(100);
  check(answers() === 'two allow', `a click on a new plan sent ${answers()}`);
  // A key can only have been meant for the button that has the focus.
  await keep.press('Enter');
  await until('the keyboard answers at once', () => answers() === 'two allow,three deny');
  check(!fx.problems.length, 'fixture problems');
}

async function desktopPolishQuestionKeys(open) {
  const { page, fx } = await open({ viewport: { width: 1280, height: 800 } });
  const answer = '/api/agent/question/answer';
  fx.live = { run: 'run-7', pending_question: { token: 'keys', questions: [
    { id: 'suites', header: 'Suites', question: 'Which suites?', multiple: true, custom: false, options: [{ label: 'Unit' }, { label: 'Browser' }] },
    { id: 'note', header: 'Note', question: 'Anything else?', multiple: false, custom: true, options: [] },
  ] } };
  await openDetail(page);
  const form = page.locator('.question-form');
  const [unit, browserSuite] = ['Unit', 'Browser'].map((name) => form.getByRole('checkbox', { name }));
  const note = form.locator('.question-custom input');
  const nothingSent = async (what) => {
    await nextFrame(page);
    check(fx.count(answer) === 0 && await exists(page, '.question-form'), `${what} sent the form`);
  };
  await note.fill('First line');
  await unit.focus();
  await page.keyboard.press('Space');
  await page.keyboard.press('Tab');
  await page.keyboard.press('Enter');
  await nothingSent('Enter on a checkbox');
  check(await unit.isChecked() && await browserSuite.isChecked() && await isFocused(browserSuite), 'Enter did not tick the checkbox');
  await page.keyboard.press('Shift+Enter');
  await nothingSent('Shift+Enter on a checkbox');
  check(!await browserSuite.isChecked(), 'Enter does not clear a ticked checkbox');
  await page.keyboard.down('Enter');
  await page.keyboard.down('Enter');
  await page.keyboard.up('Enter');
  await nothingSent('a held Enter');
  check(await browserSuite.isChecked(), 'a held Enter ticked the checkbox more than once');

  await note.focus();
  await page.keyboard.press('Shift+Enter');
  await nothingSent('Shift+Enter in a text answer');
  check(await note.inputValue() === 'First line' && await isFocused(note), 'Shift+Enter changed the answer');
  await form.getByRole('button', { name: 'Submit answers' }).focus();
  await page.keyboard.press('Shift+Enter');
  await nothingSent('Shift+Enter on Submit answers');
  // An Enter that ends an IME composition belongs to the browser: the form leaves it alone.
  const untouched = await note.evaluate((el) => [{ isComposing: true }, { keyCode: 229 }].map((init) =>
    el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true, cancelable: true, ...init }))).join());
  check(untouched === 'true,true', 'the form took a key from an IME composition');

  await note.press('Enter');
  await until('Enter in a text answer still submits', () => fx.count(answer) === 1);
  check(JSON.stringify(fx.bodies(answer)[0].submission.answers) === JSON.stringify([
    { id: 'suites', choices: [0, 1], text: null }, { id: 'note', choices: [], text: 'First line' }]), 'the wrong answers were sent');
}

async function main() {
  browser = await firefox.launch({ headless: true });
  console.log(`yinz web browser checks: Firefox ${browser.version()} via Playwright (PLAYWRIGHT_BROWSERS_PATH set), server ${ORIGIN}`);
  console.log('LIVE: pages, /static assets, /api/login, /api/session, /api/logout(-all). INTERCEPTED fixtures: /api/agents, /api/history, /api/hit, /api/event, /api/tools, /api/usage, /api/prompts, /api/agent/* (bearer re-checked live).');
  if (process.env.YINZ_WEB_HEADER_BASELINE === '1') {
    for (const width of [320, 390]) for (const scheme of ['light', 'dark']) {
      await scenario(`header characterization ${width}px ${scheme}`, (open) => headerCharacterization(open, width, scheme));
    }
    return;
  }
  if (SUITE === 'sections') {
    for (const width of [320, 1280]) {
      await scenario(`sections Timeline at ${width}px`, (open) => sectionsTimeline(open, width));
    }
    await scenario('sections agent card links on phones', sectionsAgentCard);
    await scenario('sections phone Details fields and focus', (open) => sectionsAgentDetails(open, false));
    await scenario('sections desktop Info fields and focus', (open) => sectionsAgentDetails(open, true));
    await scenario('sections resumed list across detail visits', sectionsResumedVisits);
    for (const width of [850, 1150, 1280]) {
      await scenario(`sections inspector history at ${width}px`, (open) => sectionsInspectorHistory(open, width));
    }
    await scenario('sections phone card history and ownership', (open) => sectionsCardHistory(open, false));
    await scenario('sections desktop Waiting card history and ownership', (open) => sectionsCardHistory(open, true));
    await scenario('sections phone navigation, focus, reload and history', sectionsPhoneNavigation);
    await scenario('sections phone direct links, sign-out, 401 and failures', sectionsPhoneLinksAndSignOut);
    await scenario('sections phone link and menu while the plugin is down', sectionsPluginDown);
    await scenario('sections split Timeline round trip', sectionsSplit);
    await scenario('sections desktop bar, focus, capacity and sign-out', sectionsDesktop);
    await scenario('sections phone scroll position after Back', (open) => sectionsScrollReturn(open, { width: 390, height: 844 }));
    await scenario('sections desktop scroll position after Back', (open) => sectionsScrollReturn(open, { width: 1280, height: 800 }));
    return;
  }
  await scenario('default app has no section navigation', defaultNoSections);
  await scenario('desktop bar stays in agents mode before data', desktopBarBeforeData);
  await scenario('Menu sheet state survives a group change and closes on desktop', menuSheetAcrossGroupsAndTiers);
  await scenario('keyboard-only login, session-only token, repeated entry', keyboardLogin);
  await scenario('remembered login across tabs and contexts', rememberedLogin);
  await scenario('return to the last agent tab or group unless gone', resumeLastView);
  await scenario('Start cancels a delayed return to the last agent', startDuringResume);
  await scenario('grouped chat question at phone width', answerQuestion);
  await scenario('Claude permission and plan at phone width', answerPermission);
  await scenario('phone layout 320px: overflow, touch targets, text-only server strings', (open) => phoneLayout(open, 320));
  await scenario('phone layout 390px: overflow, touch targets, text-only server strings', (open) => phoneLayout(open, 390));
  await scenario('iPhone 16 Screen key row with defaults', (open) => iphoneScreenKeys(open));
  await scenario('iPhone 16 Screen key row with eight keys', (open) =>
    iphoneScreenKeys(open, ['esc', 'tab', 'enter', 'backspace', 'up', 'down', 'left', 'right']));
  for (const width of [320, 390]) {
    for (const scheme of ['light', 'dark']) await scenario(`compact agent list ${width}px ${scheme}`, (open) => compactAgentList(open, width, scheme));
  }
  await scenario('pending phone tab with history', (open) => pendingPhoneTab(open, 'run-7'));
  await scenario('pending phone tab without a run', (open) => pendingPhoneTab(open, ''));
  await scenario('pending phone tab discarded on replacement', (open) => pendingPhoneTab(open, 'run-7', true));
  await scenario('desktop split navigation remembers each agent tab', desktopAgentTabs);
  await scenario('desktop split navigation across 719px, 720px and 1440px', desktopSplitNavigation);
  await scenario('preview follows run changes from history and Agents', desktopPreviewRunChange);
  await scenario('list scroll survives both split breakpoint transitions', desktopSplitListPosition);
  await scenario('workbench resize keeps the focused waiting card visible', workbenchResizeCardFocus);
  await scenario('list scroll survives workbench resize and subsequent Agents group updates', workbenchResizeGroupUpdates);
  await scenario('desktop split rejected peer card reopens', desktopSplitPeerReopen);
  await scenario('desktop split rejected runless peer waits for fresh verification', desktopSplitRunlessPeerReopen);
  await scenario('desktop split shares a runless Agents lookup across resizing', desktopSplitSharedAgents);
  await scenario('desktop split Move promotes the preview and preserves Back', desktopSplitMove);
  await scenario('desktop split landscape inset header actions fit and work', desktopSplitLandscapeHeader);
  await scenario('desktop split close falls back after closing the last agent in a group', desktopSplitClose);
  await scenario('desktop split close preserves navigation and waits for fresh groups', desktopSplitCloseGroup);
  await scenario('phone Close queues a fresh list read on resume', narrowCloseWithPendingList);
  await scenario('phone Close preserves the group from a direct detail link', narrowCloseFromDirectLink);
  await scenario('phone Close returns to the destination group after Move', narrowCloseAfterMove);
  await scenario('phone Close waits for fresh Agents after Back and Forward', (open) => narrowCloseWithPendingDestination(open, false));
  await scenario('phone Close keeps an ungrouped destination on reload', (open) => narrowCloseWithPendingDestination(open, true));
  await scenario('desktop split Latest preserves Back', desktopSplitLatest);
  await scenario('desktop split scrolling and live controls', desktopSplitControls);
  await scenario('workbench command row, shared Agents status and Next', (open) => workbenchCommands(open, false));
  await scenario('workbench command row with coarse targets', (open) => workbenchCommands(open, true));
  await scenario('workbench preserves shared sheets during resize', workbenchSharedSheets);
  await scenario('workbench launch after destination group closes', (open) => manageClosedLaunchGroup(open, false, 1100));
  await scenario('workbench Push shares state and recovers from errors', workbenchPush);
  await scenario('workbench Push resume preserves endpoint ownership across sign-ins', workbenchPushOwnership);
  for (const minimum of [20, 26, 27, 28, 30, 32, 33, 35, 37, 39, 48, 72]) {
    await scenario(`workbench command row and Push with enlarged text (${minimum}px)`, (open) => workbenchPush(open, minimum), {
      firefoxUserPrefs: { 'font.minimum-size.x-western': minimum },
    });
  }
  await scenario('workbench Siri disclosure, actions and keyboard access', workbenchSiri);
  await scenario('workbench Siri reveals focus in a short viewport', workbenchSiriShortViewport, {
    firefoxUserPrefs: { 'font.minimum-size.x-western': 26 },
  });
  await scenario('compact agent list 1024px desktop', (open) => compactAgentList(open, 1024, 'light'));
  await scenario('short phone viewport with a long retry and sparse cached card', cachedAgentList);
  await scenario('Agents group membership, fallback and poll updates', groupedAgentList);
  await scenario('Agents group scroll through history', groupHistoryScroll);
  await scenario('Agents group heading stays pinned', pinnedGroupHeading);
  await scenario('Agents group dialog focus through polls and history', groupDialogFocus);
  await scenario('Agents peer group ownership during session name reuse', peerGroupOwnership);
  await scenario('Agents peer waiting order during session name reuse', peerWaitingOrder);
  await scenario('Agents waiting order when an idle peer loses its old name', (open) => endedWaitingOrder(open, { hold: false, peer: true }));
  await scenario('Agents waiting order when a held peer is replaced', (open) => endedWaitingOrder(open, { hold: true, peer: true }));
  await scenario('Agents waiting order when a held pane waits again', (open) => endedWaitingOrder(open, { hold: true, peer: false }));
  await scenario('Agents peer focus across republication: card area', (open) => peerFocusAcrossRepublication(open, '.agent-open-area'));
  await scenario('Agents peer focus across republication: Open', (open) => peerFocusAcrossRepublication(open, '.agent-open'));
  await scenario('Agents peer focus across republication: quick key', (open) => peerFocusAcrossRepublication(open, '.quick-key[data-key="1"]'));
  await scenario('Agents peer Detail routing and draft isolation', scopedPeerDetails);
  await scenario('Agents start, move and close on a phone', manageAgent);
  for (const width of [390, 1280]) {
    await scenario(`Start agent filters worktrees at ${width}px`, (open) => startWorktreeFilter(open, width));
    await scenario(`Start agent active group branch at ${width}px`,
      (open) => manageClosedLaunchGroup(open, false, width, width === 390 ? 'suggested' : 'edited'));
  }
  await scenario('Start agent keeps a suggested branch when replacing a missing project', startSuggestedBranch);
  await scenario('Agents start, move and close on a phone: deleted launch group', (open) => manageClosedLaunchGroup(open, false));
  await scenario('Agents start, move and close on a phone: reopen after deleted launch group', (open) => manageClosedLaunchGroup(open, true));
  await scenario('Agents start, move and close on a phone: late launch with new sheet', (open) => manageLateLaunch(open, false));
  await scenario('Agents start, move and close on a phone: late launch after Forward', (open) => manageLateLaunch(open, true));
  for (const mode of ['restart', 'dismiss', 'expiry', 'leave', 'candidate', 'superseded']) {
    await scenario(`Agents start, move and close on a phone: launch ${mode}`, (open) => manageLaunchWait(open, mode));
  }
  for (const op of ['dupe', 'fork']) {
    await scenario('Agents ' + op + ' on a phone', (open) => launchFromAgent(open, op));
  }
  for (const [width, height] of [[320, 640], [375, 667], [1280, 800]]) {
    await scenario(`launch rejection: Start corrected and retried at ${width}px`, (open) => rejectedStart(open, width, height));
  }
  for (const width of [320, 1280]) {
    await scenario(`launch rejection: lost Start reply then Check launch at ${width}px`, (open) => recheckedStart(open, width));
    await scenario(`launch rejection: saved Dupe at ${width}px`, (open) => rejectedSavedDupe(open, width));
    await scenario(`launch rejection: saved Start from an agent page at ${width}px`, (open) => rejectedSavedStartOnAgent(open, width));
  }
  for (const status of [409, 400]) {
    await scenario(`launch rejection: first phone Dupe with ${status}`, (open) => rejectedPhoneDupe(open, status));
    await scenario(`launch rejection: Start reopened before a ${status}`, (open) => rejectedStartReopenedInFlight(open, status));
    await scenario(`launch rejection: agent page launches reopened before a ${status}`, (open) => rejectedAgentTaskReopenedInFlight(open, status));
  }
  await scenario('launch rejection: Start answered after leaving its form', rejectedStartAfterLeaving);
  await scenario('launch rejection: saved Dupe and Fork from another form', rejectedSavedElsewhere);
  await scenario('launch rejection: reply after crossing 1100px', rejectionAcrossRemount);
  await scenario('launch rejection: toolbar Dupe and Fork', rejectedToolbarLaunch);
  await scenario('launch rejection: toolbar Dupe and Fork after opening another agent', rejectedToolbarLaunchOnAnotherAgent);
  await scenario('Agents split launch wait after list unmounts', (open) => splitLaunchWait(open, false));
  await scenario('Agents split launch wait dismissed from detail', dismissDetailLaunch);
  await scenario('Agents split launch wait after forgetting Muse', (open) => splitLaunchWait(open, true));
  await scenario('Agents start, move and close on a phone: Muse first prompt', manageMuseLaunch);
  await scenario('Agents start, move and close on a phone: late close', manageLateClose);
  await scenario('Agents peer desktop Focus response and controls', peerDesktopFocus);
  await scenario('action toolbar visibility for local, peer and stored agents', actionToolbarVisibility);
  await scenario('action toolbar boundary and resize at 719px and 720px', actionToolbarBoundary);
  await scenario('action toolbar inline Interrupt', actionToolbarInterrupt);
  await scenario('action toolbar Focus outcomes for local and peer agents', actionToolbarFocus);
  await scenario('action toolbar Dupe and Fork persistence', actionToolbarLaunch);
  await scenario('action toolbar implicit preview tab switch', actionToolbarImplicitTabs);
  await scenario('action toolbar fits split and desktop widths', actionToolbarFits);
  await scenario('action toolbar fits with enlarged text', (open) => actionToolbarFits(open, true), {
    firefoxUserPrefs: { 'font.minimum-size.x-western': 24 },
  });
  await scenario('action toolbar keyboard', actionToolbarKeyboard);
  await scenario('right inspector: Info at 1280px and 1440px', rightInspectorInfo);
  await scenario('right inspector: collapse and expand geometry', rightInspectorGeometry);
  await scenario('right inspector: lineage history', rightInspectorLineage);
  await scenario('right inspector: tab=details bookmarks', rightInspectorBookmarks);
  await scenario('right inspector: drawer at 720px and 1024px', rightInspectorDrawer);
  await scenario('inspector workbench: Reader column at 1280px', workbenchReaderColumn);
  await scenario('inspector workbench: Reader drawer at 1024px', workbenchReaderDrawer);
  await scenario('inspector workbench: Keys instant and sequence', workbenchKeys);
  await scenario('inspector workbench: Keys target_changed', workbenchKeysTargetChanged);
  await scenario('inspector workbench: Prompts filter and insertion', workbenchPrompts);
  await scenario('inspector workbench: agent switch clears and aborts', workbenchAgentSwitch);
  await scenario('inspector workbench: tier handoff at 719px and 720px', workbenchTierHandoff);
  await scenario('inspector workbench: phone sheets below 720px', workbenchPhoneSheets);
  await scenario('inspector tasks: Start beside a detail, recovery and inline Forget at 1280px', inspectorTasksStart);
  await scenario('inspector tasks: Start carries across navigation and launches into the shown group', inspectorTasksStartCarry);
  await scenario('inspector tasks: Start reply fenced after a tier drop and Back', inspectorTasksStartFence);
  await scenario('inspector tasks: agent-less Start at 1100px', inspectorTasksStartAgentless);
  await scenario('inspector tasks: Move destinations, errors and preview promotion', inspectorTasksMove);
  await scenario('inspector tasks: Close confirmation and return', inspectorTasksClose);
  await scenario('inspector tasks: automatic exit, late replies and busy locks', inspectorTasksExit);
  await scenario('inspector tasks: tabs, skip link and one task at a time', inspectorTasksTabs);
  await scenario('inspector tasks: Dupe and Fork Check launch recovery', inspectorTasksRecovery);
  await scenario('inspector tasks: state across 1100px and band changes', inspectorTasksResize);
  await scenario('inspector tasks: busy lock across 720px', inspectorTasksBusyAcrossPhone);
  await scenario('inspector tasks: busy lock disables Dupe and Fork recovery', inspectorTasksBusyRecovery);
  await scenario('inspector tasks: Start in active group after destination closes', (open) => manageClosedLaunchGroup(open, false, 1280));
  await scenario('desktop workbench: Split Timeline and Term at 1280x800', desktopSplit);
  await scenario('desktop workbench: Split at 1440x900, busy tasks and tier fallbacks', desktopSplitTiers);
  await scenario('desktop workbench: stored and unavailable agents fall back from Split and Term', desktopSplitFallbacks);
  await scenario('desktop workbench: Ctrl+Enter and Cmd+Enter send at 1280x800', desktopComposerChord);
  await scenario('desktop workbench: workbench smoke with zero clipped controls at 1280x800 and 1440x900', desktopWorkbenchSmoke);
  await scenario('desktop ux: selection, hover and command colors', desktopUxColors);
  await scenario('desktop ux: Next opens waiting agents', desktopUxNext);
  await scenario('desktop ux: Next reopens a rejected peer', desktopUxNextReopensPeer);
  await scenario('desktop ux: cards hold still under the pointer', desktopUxSteadyCards);
  await scenario('desktop ux: waiting agents in other groups', desktopUxElsewhere);
  await scenario('desktop ux: waiting age and compact cards', (open) => desktopUxWaitingAge(open, false));
  await scenario('desktop ux: waiting age and compact cards with coarse targets', (open) => desktopUxWaitingAge(open, true));
  await scenario('desktop ux: compact header and reading column', desktopUxHeader);
  await scenario('desktop ux: message typography', desktopUxTypography);
  await scenario('desktop ux: decision card arrives in view', desktopUxDecision);
  await scenario('desktop ux: Term points to the web answer', desktopUxAnswerFromTerm);
  await scenario('desktop ux: composer guidance and key labels', desktopUxComposer);
  await scenario('desktop polish: switching agents keeps the page in place', polishSwitch);
  await scenario('desktop polish: switching to a peer keeps the page in place', polishPeerSwitch);
  await scenario('desktop polish: saved text of an agent that is gone', polishSavedText);
  await scenario('desktop polish: a failed first read', polishFailedRead);
  await scenario('desktop polish: the center without an agent', polishEmptyCenter);
  await scenario('desktop polish: Start, Check launch, Move and Close show progress', polishTaskProgress);
  await scenario('desktop polish: Interrupt shows that Esc is on its way', polishInterrupt);
  await scenario('desktop polish: pressed controls move nothing', polishSteadyControls);
  await scenario('desktop polish: loading texts name what loads', polishLoadingTexts);
  await scenario('desktop polish: a sent message leaves the prompt box', polishSentMessage);
  await scenario('desktop polish: undelivered text returns only to a blank box', polishUndelivered);
  await scenario('desktop polish: a queued message stays until the agent takes it up', polishQueuedMessage);
  await scenario('desktop polish: typing continues after /clear', polishDraftAfterClear);
  await scenario('desktop polish: a conversation replaced elsewhere holds the draft', polishHeldDraft);
  await scenario('desktop polish: the rest of a sentence is held', polishRestOfSentence);
  await scenario('desktop polish: a draft that is not being typed stays behind', polishDraftLeftBehind);
  await scenario('desktop polish: writing to a previewed agent opens it', polishPreviewClaim);
  await scenario('desktop polish: a past prompt opens a previewed agent', polishPreviewPastPrompt);
  await scenario('desktop polish: a refused Enter says why', polishRefusedEnter);
  await scenario('desktop polish: the send key is a choice', polishSendKey);
  await scenario('desktop polish: the prompt box fits its text', polishFittingBox);
  await scenario('desktop polish: a disabled Send looks disabled', polishSendLook);
  await scenario('desktop polish: a long message opens in place', desktopPolishOpenInPlace);
  await scenario('desktop polish: an opened message belongs to its run and visit', desktopPolishOpenInPlaceEnds);
  await scenario('desktop polish: prompts keep their line breaks', desktopPolishPromptLines);
  await scenario('desktop polish: replies fill the reading column', desktopPolishColumn);
  await scenario('desktop polish: the day appears once', desktopPolishDays);
  for (const width of [1280, 1100, 390]) {
    await scenario(`desktop polish: a click on a request that just appeared at ${width}px`, (open) => desktopPolishFreshRequest(open, width));
  }
  await scenario('desktop polish: a double-click on the way to a request', desktopPolishJumpToRequest);
  await scenario('desktop polish: Enter and Shift+Enter in a question form', desktopPolishQuestionKeys);
  await scenario('desktop polish: a prompt that another agent did not get', desktopPolishUndelivered);
  await scenario('desktop polish: each outcome is told once, with its agent', desktopPolishOutcomeMessages);
  await scenario('desktop polish: drafts left behind are marked', desktopPolishDrafts);
  await scenario('desktop polish: agents that finished elsewhere', desktopPolishFinished);
  await scenario('desktop polish: a new agent waits while you type', desktopPolishLaunchWhileTyping);
  await scenario('desktop polish: a new agent opens with its prompt box focused', desktopPolishLaunchFocus);
  await scenario('desktop polish: a double-click on a card key answers once', desktopPolishDoublePress);
  await scenario('desktop polish: keys typed while Term reconnects are not sent', polishLostKeys);
  await scenario('desktop polish: keys typed on a dead connection are reported', polishDeadLink);
  await scenario('desktop polish: Term keeps typing only across a rollover that works', polishRollover);
  await scenario('desktop polish: the terminal status line', polishStatus);
  await scenario('desktop polish: Ctrl+C copies a terminal selection', polishCopy);
  await scenario('desktop polish: a clicked quick key is pressed once', polishQuickKeys);
  await scenario('desktop polish: the way in and out of the terminal', polishTerminalFocus);
  await scenario('desktop polish: the terminal after /clear', polishTerminalAfterClear);
  await scenario('desktop polish: 24-bit terminal colors', polishTerminalColors);
  await scenario('everyday use: the inspector resizes and keeps its width', everydayInspectorWidth);
  await scenario('everyday use: the status label holds still', everydaySteadyStatus);
  await scenario('everyday use: answers survive leaving the question', everydayKeptAnswers);
  await scenario('everyday use: a phone moves on to the next waiting agent', everydayPhoneTriage);
  await scenario('everyday use: tool calls read as records', everydayToolRecords);
  await scenario('everyday use: a file link shows its line', everydayCitedLine);
  await scenario('everyday use: Latest and sending reach the end', everydayLatest);
  await scenario('everyday use: terminal text stays readable', everydayReadableTerminal);
  await scenario('everyday use: a press on a card that just moved sends no key', everydaySettledKeys);
  await scenario('everyday use: keys work when only something above the screen changed', everydayAnchoredKeys);
  await scenario('everyday use: a failed answer and the question after it', everydayFailedAnswer);
  await scenario('everyday use: an answer on its way is not sent twice', everydayAnswerInFlight);
  await scenario('everyday use: an agent that needs its terminal opens there', everydayUndecidedTab);
  await scenario('everyday use: a refused peer opens again', everydayReopenedPeer);
  await scenario('everyday use: focus after Send and Close', everydayFocusAfterActions);
  await scenario('everyday use: a terminal reader keeps the place', everydayTerminalReader);
  await scenario('everyday use: Start agent recalls the last start', everydayStartMemory);
  await scenario('everyday use: failures stay longer than successes', everydayFailureToast);
  await scenario('Agents scoped peer retry through cache loss', scopedPeerRetry);
  await scenario('Agents scoped draft recovery after first lookup failure', scopedPeerInitialLookupFailure);
  await scenario('Agents scoped draft recovery discards each text independently', scopedPeerDiscards);
  await scenario('Agents older peer history and unavailable controls', olderPeerHistory);
  await scenario('Agents Next waiting agent navigation', nextWaitingAgent);
  await scenario('Agents headings for whitespace-colliding session names', whitespaceSessionHeadings);
  await scenario('Agents keyboard focus through automatic group moves and reorders', agentListPollFocus);
  await scenario('Agents keyboard focus guards during automatic updates', agentListPollFocusGuards);
  await scenario('Agents polls respect keyboard focus outside built-in card controls', agentListPollFocusOutsideCards);
  await scenario('Tab Groups panel labels, counts and one-click navigation at 1280px', tabGroupsPanelLabels);
  await scenario('Tab Groups panel capped scrollport with 30 groups', tabGroupsPanelCap);
  await scenario('Tab Groups panel unpins in a short viewport with enlarged text', tabGroupsPanelShortViewport, {
    firefoxUserPrefs: { 'font.minimum-size.x-western': 26 },
  });
  await scenario('Tab Groups panel All | Waiting filter', tabGroupsPanelFilter);
  await scenario('Tab Groups panel focus across Agents polls', tabGroupsPanelPollFocus);
  await scenario('Tab Groups panel focus across tier changes', tabGroupsPanelTierFocus);
  await scenario('Tab Groups panel compact desktop cards with fine pointer', (open) => tabGroupsPanelCompactCards(open, false));
  await scenario('Tab Groups panel compact desktop cards with coarse pointer', (open) => tabGroupsPanelCompactCards(open, true));
  await scenario('Tab Groups panel absent at 390px and 1024px', tabGroupsPanelAbsent);
  for (const width of [320, 390, 1024]) for (const scheme of ['light', 'dark']) {
    await scenario(`compact detail ${width}px ${scheme}`, (open) => compactDetail(open, width, scheme));
  }
  await scenario('interactive terminal viewport pinning', terminalViewport);
  await scenario('interactive terminal stream', terminalStream);
  for (const width of [320, 390]) for (const scheme of ['light', 'dark']) {
    await scenario(`interactive terminal ${width}px ${scheme}`, (open) => terminalInteraction(open, width, scheme));
  }
  await scenario('detail disclosure fallbacks and quota discovery', detailFallbacks);
  await scenario('pane annotation card link names', issueCardLabels);
  await scenario('pane annotation header link keyboard focus', (open) => issueHeaderFocus(open));
  await scenario('pane annotation header link keyboard focus in the inspector', (open) => issueHeaderFocus(open, 1440));
  for (const width of [320, 390]) for (const scheme of ['light', 'dark']) {
    await scenario(`detail safety ${width}px ${scheme}`, (open) => detailSafety(open, width, scheme));
  }
  await scenario('Swamp appearance and same-origin font in both system color schemes', swampAppearance);
  await scenario('safe-area CSS and manifest', safeAreaManifest);
  await scenario('safe-area installed phone detail header', installedPhoneHeader);
  await scenario('sheet focus trap, Escape and focus restore; keys and interrupt', sheetsKeyboard);
  await scenario('keyboard composer and past prompts', composerKeyboard);
  await scenario('Timeline response spinner', timelineResponseSpinner);
  await scenario('Timeline response spinner for a peer with recorded history', (open) => peerTimelineHandoff(open, true));
  await scenario('Timeline response spinner for a peer without a recorded run', (open) => peerTimelineHandoff(open, false));
  await scenario('Timeline response spinner confirmation while hidden', hiddenTimelineConfirmation);
  await scenario('readers and prepend keeps the reading anchor', readerPrepend);
  await scenario('chat file preview on a phone', chatFilePreview);
  await scenario('chat file preview from a reader across retargets', readerFilePreview);
  await scenario('cached timeline renders while a reopened chat catches up', cachedTimelineRevisit);
  await scenario('delayed font swap preserves timeline position', delayedTimelineFont);
  await scenario('new-message catch-up when the agent card updates first', listAheadOfTimeline);
  await scenario('new-message card update while hidden with history pending', open => listAheadOfTimeline(open, true));
  await scenario('new-message card updates respect history backoff', cardDuringBackoff);
  await scenario('new-message paged delivery and keyboard jump to a late reply', pagedCardReply);
  await scenario('new-message anchoring (pinned vs reading)', newMessages);
  await scenario('hidden document pauses polling; foreground refreshes immediately', hiddenForeground);
  await scenario('offline banner, backoff and Retry-After without request storms', offlineRetryAfter);
  await scenario('network and auth failure while drafting keep the draft, no send', draftAuthLoss);
  await scenario('auth failure while sending: uncertain, no auto-resend, same-id retry', sendAuthLoss);
  await scenario('reload recovery of uncertain submissions and same-id retry', reloadRecovery);
  await scenario('agent gone, retarget and stored-run browsing', goneRetargetStored);
  await scenario('back returns through history', backThroughHistory);
  await scenario('live logout and logout everywhere', logoutFlows);
  await scenario('workbench native logout and logout all', workbenchLogout);
  await scenario('workbench logout clears credentials on transport error', (open) => workbenchLogout(open, true));
  await scenario('workbench logout clears credentials on native 401', workbenchExpiredLogout);
}

let exitCode = 1;
const shutdown = async () => {
  for (const c of contexts) await c.close().catch(() => {});
  if (browser) await browser.close().catch(() => {});
};
for (const signal of ['SIGINT', 'SIGTERM']) {
  process.on(signal, () => {
    shutdown().finally(() => process.exit(130));
  });
}
try {
  await main();
  const failed = results.filter((r) => !r.ok);
  const expect = process.env.YINZ_WEB_BROWSER_EXPECT;
  const names = results.map((r) => r.name).join('; ');
  // CI supplies the historical scenarios for both suites. Local filters and
  // shards remain independent of this inventory.
  const required = JSON.parse(process.env.YINZ_WEB_BROWSER_REQUIRED ?? '[]');
  const ran = new Set(results.map((r) => `${SUITE}.${r.name}`));
  const missing = required.filter((key) => key.startsWith(`${SUITE}.`) && !ran.has(key));
  if (missing.length) {
    console.log(`FAIL: missing browser regression scenarios ${missing.join('; ')}`);
  } else if (expect !== undefined && !/^[1-9]\d*$/.test(expect)) {
    console.log(`FAIL harness: YINZ_WEB_BROWSER_EXPECT must be a positive integer, not ${JSON.stringify(expect)}`);
  } else if ((FILTER || SHARD) && !results.length) {
    // A filter or shard that selects nothing must not pass vacuously.
    const selection = [FILTER && `filter ${JSON.stringify(FILTER)}`,
      SHARD && `shard ${SHARD.index + 1}/${SHARD.count}`].filter(Boolean).join(' and ');
    console.log(`FAIL: no browser scenarios matched ${selection}`);
  } else if (expect !== undefined && results.length !== Number(expect)) {
    console.log(`FAIL: expected ${expect} browser scenarios for filter ${JSON.stringify(FILTER)}, matched ${results.length}: ${names}`);
  } else {
    const total = results.reduce((sum, r) => sum + r.seconds, 0);
    console.log(`${failed.length ? 'FAIL' : 'PASS'}: ${results.length - failed.length}/${results.length} browser scenarios passed in ${total.toFixed(0)}s`);
    exitCode = failed.length ? 1 : 0;
  }
} catch (e) {
  console.log(`FAIL harness: ${redact(e && e.stack ? e.stack : e)}`);
  exitCode = 1;
} finally {
  await shutdown();
}
process.exit(exitCode);
