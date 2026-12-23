// Send keys to the captured complete identity: all 19 allowlisted keys.
// One explicit request per tap of Send (Sequence, up to eight keys) or per key
// (Instant, desktop only); never queued, replayed or retried.
//
// The owner (DetailView) holds the pad state `{ mode, keys, busy, result }` and
// a lock ref, so the state survives inspector tab switches, drawer dismissal
// and the hand-off to the phone sheet, and a remount during a send cannot
// unlock a second one. KeysSheet (below 720 px) and the inspector's Keys tab
// share KeysPad and the same request and target_changed handling.
import { QUICK_KEYS, describeError } from '../api.js';
import { html, useRef, keyLabel, keyName, doneText, cx, FAILED } from './ui.js';
import { Sheet } from './sheets.js';

export const KEYS_IDLE = Object.freeze({ mode: 'sequence', keys: [], busy: false, result: null });
const MAX_SEQUENCE = 8;

// Only an unavailable pad uses the disabled attribute. Busy, full and
// empty states use aria-disabled and are refused by the handlers, so a key or
// Send pressed from the keyboard keeps focus: a disabled focused button drops
// focus to <body>, and the drawer then closes on the next keystroke.
const held = (off, locked) => (!off && locked ? 'true' : null);

/** The pad's default, keeping a send in flight locked until its reply. */
export function resetKeys(state) {
  return state.busy ? { ...KEYS_IDLE, busy: true } : KEYS_IDLE;
}

function keysActions({ env, target, state, setState, lock, onTargetGone, instant = false }) {
  async function post(keys, instant) {
    if (!keys.length || lock.current || state.busy) return;
    lock.current = true;
    setState((s) => ({ ...s, busy: true, result: null }));
    let r;
    try {
      r = await env.api.post('/api/agent/keys', { agent: target, keys });
    } finally {
      lock.current = false;
    }
    if (r.status === 409 || r.data?.response?.outcome === 'target_changed') {
      const message = 'The agent changed or disappeared. The keys were not sent.';
      setState((s) => ({ ...s, busy: false, result: message }));
      env.toast(message, FAILED);
      onTargetGone();
    } else if (r.ok) {
      const result = doneText(r.data?.response, `Sent ${keys.map(keyLabel).join(' ')}.`);
      setState((s) => ({ ...s, busy: false, result, keys: instant ? s.keys : [] }));
    } else {
      const result = `Not confirmed: ${describeError(r)} Check the screen before sending again.`;
      setState((s) => ({ ...s, busy: false, result }));
    }
  }
  return {
    send: () => post(state.keys, false),
    clear: () => setState((s) => (s.busy ? s : { ...s, keys: [] })),
    press: (k) => {
      if (instant) post([k], true);
      else setState((s) => (!s.busy && s.keys.length < MAX_SEQUENCE ? { ...s, keys: [...s.keys, k] } : s));
    },
  };
}

function SequenceButtons({ state, actions, disabled }) {
  const locked = held(disabled, !state.keys.length || state.busy);
  return html`<button type="button" class="button" id="keys-clear" disabled=${disabled} aria-disabled=${locked}
      onClick=${actions.clear}>Clear</button>
    <button type="button" class="button button-primary" id="keys-send" disabled=${disabled} aria-disabled=${locked}
      aria-busy=${state.busy ? 'true' : null} onClick=${actions.send}>
      ${state.busy ? 'Sending…' : 'Send'}</button>`;
}

/**
 * The key grid with its sequence preview and result. `modes` offers the
 * Instant | Sequence choice and renders Clear and Send inline (the inspector);
 * without it the pad is Sequence only and the sheet owns the buttons.
 */
export function KeysPad({ env, target, state, setState, lock, onTargetGone, modes = false, disabled = false, reason = null }) {
  const instant = modes && state.mode === 'instant';
  const actions = keysActions({ env, target, state, setState, lock, onTargetGone, instant });
  const full = !instant && state.keys.length >= MAX_SEQUENCE;
  const grid = useRef(null);
  function press(k, event) {
    actions.press(k);
    // After a mouse press, Enter or Space must not send the key again. The focus stays in
    // the pad, so the drawer stays open.
    if (instant && event.detail && window.matchMedia('(pointer: fine)').matches) grid.current.focus({ preventScroll: true });
  }
  const setMode = (mode) => setState((s) => (s.busy || s.mode === mode ? s : { ...s, mode, keys: [] }));
  return html`<div class="keys-pad">
    ${modes ? html`<div class="segmented keys-modes" role="group" aria-label="Send mode">
      ${[['sequence', 'Sequence'], ['instant', 'Instant']].map(([mode, label]) => html`<button type="button" key=${mode}
        class=${cx('segment', state.mode === mode && 'segment-active')} id=${`keys-mode-${mode}`}
        aria-pressed=${state.mode === mode ? 'true' : 'false'} disabled=${disabled}
        aria-disabled=${held(disabled, state.busy)}
        onClick=${() => setMode(mode)}>${label}</button>`)}
    </div>` : null}
    ${reason ? html`<p class="composer-reason" id="keys-unavailable">${reason}</p>` : null}
    ${instant ? html`<p class="hint" id="keys-instant-hint">Each key is sent once, as soon as you press it.</p>`
      : html`<p class="keys-sequence" id="keys-sequence" aria-live="polite">${state.keys.length ? state.keys.map(keyLabel).join(' ') : 'No keys selected'}</p>`}
    <div class="key-grid" role="group" aria-label="Keys" tabindex=${instant ? -1 : null} ref=${grid}>
      ${QUICK_KEYS.map((k) => html`<button type="button" class="quick-key" data-key=${k} aria-label=${keyName(k)}
        disabled=${disabled} aria-disabled=${held(disabled, full || state.busy)} onClick=${(event) => press(k, event)}>${keyLabel(k)}</button>`)}
    </div>
    ${modes && !instant ? html`<div class="keys-actions"><${SequenceButtons} state=${state} actions=${actions} disabled=${disabled} /></div>` : null}
    ${state.result && !disabled ? html`<p class="keys-result" id="keys-result" role="status">${state.result}</p>` : null}
  </div>`;
}

export function KeysSheet({ env, target, state, setState, lock, onClose, onTargetGone, fallbackFocusRef, opener }) {
  const actions = keysActions({ env, target, state, setState, lock, onTargetGone });
  // Closing discards the sequence, as the sheet always has.
  function close() {
    setState(resetKeys);
    onClose();
  }
  return html`<${Sheet} id="sheet-keys" title="Send keys" onClose=${close} fallbackFocusRef=${fallbackFocusRef} opener=${opener}
    footer=${html`<${SequenceButtons} state=${state} actions=${actions} />`}>
    <${KeysPad} env=${env} target=${target} state=${state} setState=${setState} lock=${lock} onTargetGone=${onTargetGone} />
  <//>`;
}
