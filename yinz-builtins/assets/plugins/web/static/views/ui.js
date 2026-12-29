// Shared view primitives. This module owns the ONLY raw-HTML property use in the
// app: ServerHtml renders server-produced, escaped `*html` fields. Every other
// value (titles, errors, agent text, prompts) is rendered as text.
import { createContext, h, render } from '../vendor/preact.module.js';
import { useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from '../vendor/hooks.module.js';
import htm from '../vendor/htm.module.js';
import { createPoller, describeError, freshnessText } from '../api.js';

export const html = htm.bind(h);
export { h, render, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState };

export function ServerHtml({ html: markup, class: cls = '', tag = 'div', id }) {
  return h(tag, { class: `server-html ${cls}`.trim(), id, dangerouslySetInnerHTML: { __html: typeof markup === 'string' ? markup : '' } });
}

/** A Mac, iPhone or iPad, whose shortcuts use Cmd. */
export const APPLE = /^(Mac|iP)/.test(globalThis.navigator?.platform ?? '');

export function cx(...parts) {
  return parts.filter(Boolean).join(' ');
}

// Modified clicks keep the link's own behavior, such as opening a new tab.
export function plainClick(event) {
  return event.button === 0 && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey;
}

/** Re-render periodically for ages and countdowns. */
export function useNow(intervalMs = 1000) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(t);
  }, [intervalMs]);
  // Renders caused by new data must not show a countdown or age up to one tick stale.
  return Math.max(now, Date.now());
}

/**
 * One poller per resource identity (`key`). Changing the key or unmounting stops
 * the old poller (aborting its request and fencing late completions).
 */
export function usePoller({ key, run, intervalMs, enabled = true, paused = false, freshOnResume = false, env }) {
  const [state, setState] = useState(null);
  const pausedRef = useRef(paused);
  pausedRef.current = paused;
  const runRef = useRef(run);
  runRef.current = run;
  const pollerRef = useRef(null);
  const refreshOnResume = useRef(null);
  function syncVisibility(poller) {
    const visible = !pausedRef.current && !env.visibility.isHidden();
    if (visible && (refreshOnResume.current === poller || (freshOnResume && poller.state.paused))) {
      refreshOnResume.current = null;
      // visibilityChanged starts a read or restores its retry timer when idle.
      // An outstanding read predates the mutation or pause and needs a successor.
      if (poller.state.loading) poller.refresh({ afterInflight: true });
    }
    if (poller.requestId) poller.visibilityChanged();
    else if (!pausedRef.current) poller.start();
  }
  useEffect(() => {
    if (!enabled) {
      setState(null);
      return undefined;
    }
    const poller = createPoller({
      run: (ctx) => runRef.current(ctx),
      intervalMs,
      isHidden: () => pausedRef.current || env.visibility.isHidden(),
      onUpdate: setState,
    });
    pollerRef.current = poller;
    const unsubscribe = env.visibility.subscribe(() => syncVisibility(poller));
    return () => {
      unsubscribe();
      poller.stop();
      if (refreshOnResume.current === poller) refreshOnResume.current = null;
      if (pollerRef.current === poller) pollerRef.current = null;
    };
  }, [key, enabled]);
  useEffect(() => {
    const poller = pollerRef.current;
    if (poller) syncVisibility(poller);
  }, [key, enabled, paused]);
  useEffect(() => { pollerRef.current?.setIntervalMs(intervalMs); }, [intervalMs]);
  const refresh = useCallback((options) => {
    const poller = pollerRef.current;
    if (poller && !pausedRef.current) return poller.refresh(options);
    if (poller && options?.afterInflight) refreshOnResume.current = poller;
    return Promise.resolve(null);
  }, []);
  const requestId = useCallback(() => pollerRef.current?.requestId ?? 0, []);
  return [enabled ? state : null, refresh, requestId];
}

export function Banner({ id, tone = 'info', children, actions, focusRef }) {
  return html`<div id=${id} class=${cx('banner', `banner-${tone}`)} role=${tone === 'error' || tone === 'warn' ? 'alert' : 'status'}
    ref=${focusRef} tabindex=${focusRef ? -1 : undefined}>
    <div class="banner-text">${children}</div>
    ${actions ? html`<div class="banner-actions">${actions}</div>` : null}
  </div>`;
}

/** An area that is still loading. `label` names what is coming, such as "Loading
 * timeline…". It appears after a short delay, so a fast reply shows no flash.
 * A pressed control shows its own progress with aria-busy instead (app.css). */
export function Loading({ label, id, class: cls = '' }) {
  return html`<p class=${cx('loading', cls)} id=${id} role="status">
    <span class="spinner" aria-hidden="true"></span><span class="loading-text">${label}</span></p>`;
}

/** [busy, press]: `press` runs `action`, and `busy` lasts until what it returned settles. */
export function usePressed(action) {
  const [busy, setBusy] = useState(false);
  const mounted = useRef(true);
  useLayoutEffect(() => () => { mounted.current = false; }, []);
  return [busy, () => {
    setBusy(true);
    return Promise.resolve(action()).finally(() => { if (mounted.current) setBusy(false); });
  }];
}

export function Freshness({ state, now, id }) {
  if (!state) return null;
  const stale = state.status === 'offline' || state.status === 'retrying' || state.status === 'error';
  return html`<span id=${id} class=${cx('freshness', stale && 'freshness-stale')}>${freshnessText(state, now)}</span>`;
}

const STATE_LABELS = { waiting: 'Needs you', busy: 'Working', idle: 'Idle' };
const STATE_GLYPHS = { waiting: '!', busy: '●', idle: '○' };

export function paneTitle(row, name) {
  return row?.pane?.trim() ? `[${row.pane}] ${name}` : name;
}

export function stateLabel(state) {
  if (typeof state !== 'string' || !state.trim()) return 'Unknown';
  return Object.hasOwn(STATE_LABELS, state) ? STATE_LABELS[state] : state;
}

export function StateBadge({ row }) {
  const state = row && typeof row.state === 'string' ? row.state : 'unknown';
  const known = Object.hasOwn(STATE_LABELS, state);
  return html`<span class=${cx('badge', 'state-badge', `state-${known ? state : 'unknown'}`, row && row.wait_needs_a_person && 'needs-person')}>
    <span class="state-glyph" aria-hidden="true">${known ? STATE_GLYPHS[state] : '?'}</span>
    <span class="state-text">${stateLabel(state)}</span>
  </span>`;
}

const UNSENT_LABELS = { unsent: 'Not sent', uncertain: 'Check message', draft: 'Draft' };
const UNSENT_TITLES = {
  unsent: 'A message was not sent. Open the agent to see why.',
  uncertain: 'A message may or may not have arrived. Open the agent to check it.',
  draft: 'This agent has a draft you have not sent.',
};

/** The words for a submission summary, or null when the list does not mark it. */
export function unsentLabel(summary) {
  return UNSENT_LABELS[summary] ?? null;
}

export function UnsentBadge({ summary }) {
  const label = unsentLabel(summary);
  return label ? html`<span class=${`badge badge-${summary}`} title=${UNSENT_TITLES[summary]}>${label}</span>` : null;
}

/** Labelled indicators; colour is never the only signal. Hook-supplied
 * `row.badges` are rendered server-side by the `agent-row` hook into row.html.
 * `age` is a waitingAge(); the card link's name carries its spoken form. `finished`
 * replaces Idle, and `unsent` is what the agent's prompt box still holds. */
export function RowBadges({ row, showState = true, peerSession = row?.session, age = null, finished = false, unsent = null }) {
  if (!row || (!showState && !row.focused && row.current_session !== false && !row.host && !row.bubblewrap)) return null;
  return html`<span class="badges">
    ${!showState ? null : finished ? html`<span class="badge state-badge state-finished">
      <span class="state-glyph" aria-hidden="true">✓</span>
      <span class="state-text">Finished</span>
    </span>` : html`<${StateBadge} row=${row} />`}
    ${age ? html`<span class="badge badge-age" title="Time since the agent last reported">${age.label}</span>` : null}
    <${UnsentBadge} summary=${unsent} />
    ${row.focused ? html`<span class="badge badge-focused" title="Focused on the desktop"><span aria-hidden="true">⌖</span> focused</span>` : null}
    ${row.current_session === false ? html`<span class="badge badge-peer">session ${String(peerSession || '')}</span>` : null}
    ${row.host ? html`<span class="badge badge-host">@${String(row.host)}</span>` : null}
    ${row.bubblewrap ? html`<span class="badge badge-host">Bubblewrap ${String(row.bubblewrap)}</span>` : null}
  </span>`;
}

function usageTone(display) {
  if (display.stale || !Number.isFinite(display.remaining)) return 'muted';
  if (display.remaining > 25) return 'ok';
  return display.remaining >= 10 ? 'low' : 'danger';
}

function text(value) {
  return typeof value === 'string' ? value : '';
}

/** The command palette's usage column (`agent_header`), from the server's
 * quota display: remaining weekly share, the 5-hour window, other windows, reset.
 * `stale` marks a retained reply whose refresh failed: the server computed its
 * labels when it answered, so they would otherwise stay fresh indefinitely.
 * `loading` is a first read that has not answered. */
export function UsageColumn({ display, error, stale = false, loading = false }) {
  if (loading) return html`<div class="usage usage-loading" id="usage"><${Loading} label="Loading usage…" /></div>`;
  const rows = [];
  let value = null;
  if (display && typeof display === 'object') {
    const other = Array.isArray(display.other) ? display.other.map(text).filter(Boolean) : [];
    const known = Number.isFinite(display.value);
    const quota = known || !!text(display.short) || other.length > 0;
    if (stale && !display.stale) {
      // As quota::Display marks an aged observation: label, muted tone and summary.
      display = { ...display, stale: true, weekly_label: 'Weekly · stale',
        compact: quota ? [text(display.compact), 'stale'].filter(Boolean).join(' · ') : display.compact };
    }
    if (!quota) {
      rows.push('Usage unavailable', text(display.compact) || '—', '5hr · —');
    } else {
      rows.push(text(display.weekly_label) || 'Weekly');
      value = known ? html`<span class="usage-value" data-tone=${usageTone(display)}>${display.value}%</span>` : '—';
      rows.push(value);
      rows.push(text(display.short) || '5hr · —', ...other);
    }
    rows.push(text(display.reset) || 'Reset —');
  } else {
    rows.push('Usage unavailable', error || '—', '5hr · —', 'Reset —');
  }
  const compact = display && typeof display === 'object'
    ? [text(display.compact), text(display.reset)].filter(Boolean) : [error].filter(Boolean);
  return html`<div class="usage" id="usage">
    <ul class="usage-full" aria-label="Usage">${rows.map((row) => html`<li>${row}</li>`)}</ul>
    ${compact.length ? html`<ul class="usage-compact" aria-label="Usage">${compact.map((row) => html`<li>${row}</li>`)}</ul>` : null}
  </div>`;
}

export const KEY_LABELS = { esc: 'Esc', enter: 'Enter', tab: 'Tab', up: '↑', down: '↓', left: '←', right: '→', backspace: '⌫', y: 'y', n: 'n' };
export function keyLabel(k) {
  return KEY_LABELS[k] || k;
}
const KEY_NAMES = { esc: 'Escape', enter: 'Enter', tab: 'Tab', up: 'Up arrow', down: 'Down arrow', left: 'Left arrow', right: 'Right arrow', backspace: 'Backspace' };
export function keyName(k) {
  return KEY_NAMES[k] || `Key ${k}`;
}

/** `onKey(key, event)` runs once per press. */
export function QuickKeys({ keys, disabled, onKey, label = 'Quick keys' }) {
  return html`<div class="quick-keys" role="group" aria-label=${label}>
    ${keys.map((k) => html`<button type="button" class="quick-key" data-key=${k} disabled=${disabled}
      aria-label=${keyName(k)} onClick=${(event) => onKey(k, event)}>${keyLabel(k)}</button>`)}
  </div>`;
}

/** Human summary of a keys/screen AgentResponse. */
export function responseText(response) {
  if (!response || typeof response !== 'object') return 'No reply.';
  const message = typeof response.message === 'string' && response.message.trim() ? response.message.trim() : '';
  const outcome = typeof response.outcome === 'string' ? response.outcome.replace(/_/g, ' ') : 'unknown';
  return message ? `${outcome}: ${message}` : outcome;
}

/** As responseText, but a success that carries no message says what was `done`. */
export function doneText(response, done) {
  const text = responseText(response);
  return text === 'ok' ? done : text;
}

/** The toast tone of a response: anything but an ok outcome is a failure. */
export function toneOf(response) {
  return { tone: response?.outcome === 'ok' ? 'info' : 'error' };
}

export const FAILED = Object.freeze({ tone: 'error' });

/** Milliseconds as a short duration, such as 340 ms, 1.2 s or 3m 05s. */
export function durationLabel(ms) {
  if (!Number.isFinite(ms) || ms < 0) return '';
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 59950) return `${(ms / 1000).toFixed(1)} s`;
  const seconds = Math.round(ms / 1000);
  return `${Math.floor(seconds / 60)}m ${String(seconds % 60).padStart(2, '0')}s`;
}

// Card placements share a scope in AgentPages. Timeline keeps its own scope
// for the detail visit, even while another tab is showing. A missing read
// hides controls. Only a confirmed set of offers can invalidate an edit.
const ActionContext = createContext(null);

export function PluginActionScope({ items, children }) {
  const [states] = useState(() => new Map());
  const [, redraw] = useState(0);
  function update(key, state) {
    // Set the guard synchronously, before a second placement can activate.
    if (state) states.set(key, state);
    else states.delete(key);
    redraw(n => n + 1);
  }
  useLayoutEffect(() => {
    if (!items || !states.size) return;
    const valid = new Set(items.map(item => item.action?.key));
    for (const [key, state] of states) {
      if (valid.has(key)) continue;
      state.pending?.abort();
      states.delete(key);
    }
  }, [items]);
  useLayoutEffect(() => () => {
    for (const state of states.values()) state.pending?.abort();
    states.clear();
  }, []);
  return html`<${ActionContext.Provider} value=${items && { states, update }}>${children}<//>`;
}

export function PluginActions({ api, items, overflow }) {
  const scope = useContext(ActionContext);
  if (!scope) return null;
  const controls = items.filter(item => item.action).map(({ owner, action }) =>
    html`<${PluginAction} key=${action.key} api=${api} owner=${owner} action=${action} scope=${scope} />`);
  if (!overflow || !controls.length) return controls;
  return html`<details class="card-overflow">
    <summary aria-label="More plugin actions" class="icon-button">⋯</summary>
    ${controls}
  </details>`;
}

function PluginAction({ api, owner, action, scope }) {
  const { key, publisher } = action;
  const { pending, error, status, draft = null } = scope.states.get(key) ?? {};
  const busy = !!pending;
  const opener = useRef(null);
  const editor = useRef(null);
  const form = useRef(null);
  useLayoutEffect(() => {
    if (draft !== null && document.activeElement === opener.current) editor.current?.focus();
  }, [draft !== null]);
  async function invoke(comment) {
    if (scope.states.get(key)?.pending) return;
    const controller = new AbortController();
    scope.update(key, { pending: controller, draft });
    try {
      const body = comment === undefined ? action.selection : { ...action.selection, comment };
      const result = await api.post(`/api/plugins/${owner.id}/yinz-agent-action`, body, { signal: controller.signal });
      if (controller.signal.aborted) return;
      if (api.stale(result)) return scope.update(key, null);
      if (!result.ok) return scope.update(key, { draft, error: describeError(result) });
      if (comment === undefined && typeof result.data?.comment_draft === 'string') {
        scope.update(key, { draft: result.data.comment_draft });
      } else {
        if (form.current?.contains(document.activeElement)) opener.current?.focus();
        scope.update(key, { status: comment === undefined ? 'Done' : 'Comment posted' });
      }
    } catch {
      if (!controller.signal.aborted) scope.update(key, { draft, error: 'Could not complete the action.' });
    }
  }
  return html`<div class="plugin-action">
    <button type="button" class="button" ref=${opener} aria-disabled=${busy || draft !== null}
      onClick=${() => { if (draft === null) invoke(); }}>${publisher} · ${action.label}</button>
    <span role="status">${busy ? 'Working…' : status}</span>
    ${error ? html`<p role="alert" class="error-text">${error}</p>` : null}
    ${draft !== null ? html`<div class="plugin-draft" ref=${form}>
      <label>Comment for ${publisher}
        <textarea rows="5" ref=${editor} value=${draft} readOnly=${busy}
          onInput=${event => scope.update(key, { draft: event.currentTarget.value, error })}></textarea>
      </label>
      <button class="button" type="button" aria-disabled=${busy} disabled=${!draft.trim()} onClick=${() => invoke(draft)}>Post comment</button>
      <button class="button" type="button" disabled=${busy}
        onClick=${() => { scope.update(key, null); opener.current?.focus(); }}>Cancel</button>
    </div>` : null}
  </div>`;
}
