// Bottom composer and submission retry UI, driven by submission.js.
import { describeError } from '../api.js';
import { recordView, STEERED_TEXT, UNKNOWN_TEXT } from '../submission.js';
import { html, useState, useEffect, useLayoutEffect, useMemo, useRef, cx } from './ui.js';
import { Sheet } from './sheets.js';

function useSubmissions(env) {
  const [, setVersion] = useState(0);
  useEffect(() => env.submissions.subscribe(() => setVersion((v) => v + 1)), []);
}

function rowsFor(text) {
  const lines = (text.match(/\n/g) || []).length + 1;
  const wrapped = Math.ceil(text.length / 40);
  return Math.max(1, Math.min(8, Math.max(lines, wrapped)));
}

function preview(text) {
  const t = String(text || '').replace(/\s+/g, ' ').trim();
  return t.length > 140 ? `${t.slice(0, 140)}…` : t;
}

/**
 * Past prompts with a live filter. The request belongs to the picker: closing
 * its sheet or inspector tab, or switching agents, aborts it.
 */
export function PromptsPicker({ env, onPick }) {
  const [state, setState] = useState({ loading: true, prompts: [], error: null });
  const [filter, setFilter] = useState('');
  useEffect(() => {
    const controller = new AbortController();
    env.api.get('/api/prompts', { signal: controller.signal }).then((r) => {
      if (controller.signal.aborted) return;
      const prompts = r.ok && r.data && Array.isArray(r.data.prompts) ? r.data.prompts.filter((p) => p && typeof p.text === 'string') : [];
      setState({ loading: false, prompts, error: r.ok ? null : describeError(r) });
    });
    return () => controller.abort();
  }, []);
  const shown = useMemo(() => {
    const q = filter.trim().toLowerCase();
    return q ? state.prompts.filter((p) => p.text.toLowerCase().includes(q) || String(p.description || '').toLowerCase().includes(q)) : state.prompts;
  }, [filter, state.prompts]);
  return html`<div class="prompts-picker">
    <label class="field">
      <span class="field-label">Filter</span>
      <input type="search" id="prompts-filter" class="input" value=${filter} autocomplete="off" data-autofocus
        onInput=${(e) => setFilter(e.currentTarget.value)} />
    </label>
    ${state.loading ? html`<p class="empty">Loading…</p>` : null}
    ${state.error ? html`<p class="error-text" role="alert">${state.error}</p>` : null}
    ${!state.loading && !state.error && !shown.length ? html`<p class="empty">No matching prompts.</p>` : null}
    <ul class="prompt-list">
      ${shown.slice(0, 200).map((p, i) => html`<li key=${i}>
        <button type="button" class="prompt-item" onClick=${() => onPick(p.text)}>
          <span class="prompt-text">${preview(p.text)}</span>
          ${p.description ? html`<span class="prompt-desc">${String(p.description)}</span>` : null}
        </button>
      </li>`)}
    </ul>
  </div>`;
}

function PromptsSheet({ env, onPick, onClose }) {
  return html`<${Sheet} id="sheet-prompts" title="Past prompts" onClose=${onClose} wide=${true}>
    <${PromptsPicker} env=${env} onPick=${onPick} />
  <//>`;
}

/** Append a past prompt to the target's draft on its own line. */
export function appendPrompt(env, target, text) {
  if (!target) return;
  const rec = env.submissions.get(target);
  const draft = rec ? rec.draft : '';
  env.submissions.setDraft(target, draft.trim() ? `${draft}\n${text}` : text);
}

/** Records written for an earlier identity of this pane: explicit adopt or discard. */
export function StaleSubmissions({ env, agentId, current, canPrompt, scoped = false, dock = false }) {
  useSubmissions(env);
  const records = env.submissions.staleRecords(agentId, current);
  if (!records.length) return null;
  return html`<div class=${cx('stale-submissions', dock && 'composer-dock')}>
    ${records.map((rec) => {
      const text = rec.pending ? rec.pending.text : rec.draft;
      const adopted = rec.adopted && current && rec.adopted.session_id === current.session_id && rec.adopted.kind === current.kind;
      const shared = rec.pending && rec.draft === text;
      const edited = rec.pending && rec.draft && !shared;
      return html`<div class="submission-panel submission-incompatible" role="alert" key=${`${rec.target.kind}|${rec.target.session_id}`}>
        <p class="submission-message">${rec.incompatible ? rec.incompatible.reason
          : rec.pending ? `${UNKNOWN_TEXT}. The agent is unavailable, so it cannot be retried now.`
            : 'Draft saved for this agent while it is unavailable.'}
          ${rec.incompatible && rec.pending && rec.pending.state === 'unknown' ? ` ${UNKNOWN_TEXT}.` : ''}</p>
        ${scoped ? html`<label>${rec.pending ? 'Attempted prompt' : 'Saved draft'}
          <textarea class="composer-input" readonly rows=${rowsFor(text)} value=${text}></textarea>
        </label>
        ${edited ? html`<label>Edited draft
          <textarea class="composer-input" readonly rows=${rowsFor(rec.draft)} value=${rec.draft}></textarea>
        </label>` : null}` : html`<p class="submission-text">${preview(text)}</p>`}
        <div class="submission-actions">
          ${current && canPrompt && !adopted ? html`<button type="button" class="button submission-adopt"
            onClick=${() => env.submissions.adopt(rec.target, current)}>Use as a new draft for the current conversation</button>` : null}
          ${adopted ? html`<span class="hint">Copied into the current draft.</span>` : null}
          ${scoped ? html`
            ${rec.pending && rec.pending.state !== 'sending' ? html`<button type="button" class="button"
              onClick=${() => env.submissions.discardUnavailable(rec.target, shared ? 'shared' : 'attempt')}>
              ${shared ? 'Discard shared saved text' : 'Discard attempted prompt'}</button>` : null}
            ${!shared && rec.draft ? html`<button type="button" class="button"
              onClick=${() => env.submissions.discardUnavailable(rec.target, 'draft')}>
              ${edited ? 'Discard edited draft' : 'Discard saved draft'}</button>` : null}`
            : html`<button type="button" class="button submission-discard-stale"
              onClick=${() => env.submissions.discard(rec.target)}>Discard</button>`}
        </div>
      </div>`;
    })}
  </div>`;
}

/**
 * `inspectorPrompts` ({ shown, blocked, toggle }) is set at 720 px and wider: ☰ then
 * toggles the inspector's Prompts tab instead of opening the phone sheet;
 * `blocked` shows it unavailable while a busy inspector task holds the column.
 * `onPromptsSheet` reports whether the phone sheet is mounted. `onSend` runs as a
 * prompt goes out.
 */
export function Composer({ env, live, target, enabled, onTargetChanged, desktop = false, inspectorPrompts = null, onPromptsSheet, onSend }) {
  useSubmissions(env);
  const [prompts, setPrompts] = useState(false);
  // The drawer closes on an outside pointerdown, before ☰'s click runs. A
  // pointer click uses the state seen at its pointerdown; a keyboard click
  // (detail 0) reads the live state. Each click consumes the snapshot.
  const promptsPress = useRef(null);
  const [problem, setProblem] = useState(null);
  const [discarding, setDiscarding] = useState(false);
  const canPrompt = !!live && live.can_prompt === true && !!target;
  const reason = !live ? null
    : !enabled ? 'Actions are disabled while the agent is unavailable.'
      : !canPrompt ? (typeof live.prompt_unavailable === 'string' && live.prompt_unavailable) || 'Prompting is unavailable for this agent.' : null;
  const rec = target ? env.submissions.get(target) : null;
  const view = recordView(rec);
  const persistence = target ? env.submissions.persistenceProblem(target) : null;
  const sending = view.state === 'sending';
  const draft = rec ? rec.draft : '';

  function settled(state) {
    if (state === 'steered') env.toast(STEERED_TEXT);
    else if (state === 'incompatible' || state === 'command_sent') onTargetChanged(state);
  }
  // Send and Retry turn off or leave once used, which would drop the focus and the
  // next words typed. After a tap, that would open the on-screen keyboard.
  function sent(event) {
    onSend?.();
    const tap = event?.type === 'click' && event.detail > 0
      && (event.pointerType ? event.pointerType === 'touch' : !window.matchMedia('(pointer: fine)').matches);
    if (!tap) document.getElementById('composer-input')?.focus({ preventScroll: true });
  }
  async function send(event) {
    setProblem(null);
    if (!sendDisabled) sent(event);
    const r = await env.submissions.send(target, { canPrompt: canPrompt && enabled, reason });
    if (!r.ok) setProblem(r.reason);
    else settled(r.classification?.state);
  }
  async function retry(event) {
    setProblem(null);
    sent(event);
    const r = await env.submissions.retry(target);
    if (r.classification?.verificationLost) onTargetChanged('incompatible');
    else settled(r.classification?.state);
  }
  async function discardUnconfirmed() {
    setProblem(null);
    setDiscarding(true);
    try {
      const r = await env.submissions.discardUnconfirmed(target);
      if (!r.ok) setProblem(r.reason);
    } finally {
      setDiscarding(false);
    }
  }
  function pick(text) {
    setPrompts(false);
    appendPrompt(env, target, text);
  }
  function openPrompts(event) {
    const press = promptsPress.current;
    promptsPress.current = null;
    if (!inspectorPrompts) setPrompts(true);
    else inspectorPrompts.toggle(event.detail > 0 && press !== null ? press : inspectorPrompts.shown);
  }
  const blocked = !target || !enabled || !canPrompt;
  const sendProblem = target ? env.submissions.sendProblem(target, { canPrompt: canPrompt && enabled, reason }) : 'No live agent.';
  const sendDisabled = blocked || !!sendProblem;
  const promptsSheet = prompts && !blocked;
  // Name the recipient where a prompt could be typed for the wrong agent.
  const guidance = desktop && !blocked
    ? `Message ${live?.pane?.trim() ? `[${live.pane}]` : 'this agent'} · Enter sends` : null;
  useLayoutEffect(() => {
    if (!promptsSheet) return undefined;
    onPromptsSheet?.(true);
    return () => onPromptsSheet?.(false);
  }, [promptsSheet]);

  // Enter sends and Shift+Enter inserts a newline. Ctrl+Enter and Cmd+Enter also
  // send, through the same guards; other modifier combinations keep the default.
  function onKeyDown(event) {
    if (event.key !== 'Enter' || event.shiftKey || event.altKey || (event.ctrlKey && event.metaKey)) return;
    // Some IMEs report keyCode 229 while committing text even after compositionend.
    if (event.isComposing || event.keyCode === 229) return;
    event.preventDefault();
    if (!event.repeat && !sendDisabled) void send();
  }

  return html`<div class="composer" id="composer">
    ${persistence ? html`<p class="submission-panel submission-persistence" id="submission-persistence" role="alert">
      This browser is not saving drafts (${persistence}). Your text is kept on this page only, and sending is blocked if the prompt safety record cannot be saved.</p>` : null}
    ${view.state === 'unknown' && !rec.incompatible ? html`<div class="submission-panel submission-unknown" id="submission-unknown" role="alert">
      <p class="submission-message">${view.message || UNKNOWN_TEXT}</p>
      <p class="submission-text">${preview(view.text)}</p>
      <div class="submission-actions">
        <button type="button" class="button button-primary" id="submission-retry" disabled=${!enabled} onClick=${retry}>Retry same submission</button>
        <button type="button" class="button" id="submission-discard" onClick=${() => env.submissions.discard(target)}>Discard</button>
      </div>
    </div>` : null}
    ${view.state === 'incompatible' && target ? html`<div class="submission-panel submission-incompatible" id="submission-incompatible" role="alert">
      <p class="submission-message">${view.message}</p>
      <div class="submission-actions">
        <button type="button" class="button" id="submission-reopen" disabled=${!enabled || !canPrompt} onClick=${() => env.submissions.reopen(target)}>Use the text as a new draft</button>
        <button type="button" class="button" id="submission-discard" onClick=${() => env.submissions.discard(target)}>Discard</button>
      </div>
    </div>` : null}
    ${view.state === 'failed' ? html`<div class="submission-panel submission-failed" id="submission-failed" role="alert">
      <p class="submission-message">${view.message}</p>
      ${view.unconfirmed ? html`<p class="hint">If the agent runs it later, that turn appears in the timeline without a submission.</p>` : null}
      <div class="submission-actions">
        ${view.unconfirmed ? html`<button type="button" class="button" id="submission-discard-unconfirmed" disabled=${!enabled || discarding}
          onClick=${discardUnconfirmed}>Discard unconfirmed submission</button>` : null}
        <button type="button" class="link-button" onClick=${() => env.submissions.dismissFailure(target)}>Dismiss</button>
      </div>
    </div>` : null}
    ${view.state === 'notice' ? html`<div class="submission-panel submission-notice" id="submission-notice" role="status">
      <p class="submission-message">${view.message}</p>
      <div class="submission-actions"><button type="button" class="link-button" onClick=${() => env.submissions.dismissFailure(target)}>Dismiss</button></div>
    </div>` : null}
    ${sending ? html`<p class="submission-panel submission-sending" id="submission-sending" role="status">Sending… waiting for delivery or prompt confirmation.</p>` : null}
    ${reason ? html`<p class="composer-reason" id="composer-reason">${reason}</p>` : null}
    ${problem && problem !== sendProblem ? html`<p class="composer-reason error-text" role="alert">${problem}</p>` : null}
    <div class="composer-row">
      <button type="button" class="icon-button" id="composer-prompts" aria-label="Past prompts"
        aria-haspopup=${inspectorPrompts ? null : 'dialog'} aria-controls=${inspectorPrompts ? 'detail-inspector' : null}
        aria-expanded=${inspectorPrompts ? String(inspectorPrompts.shown) : null} disabled=${blocked}
        aria-disabled=${inspectorPrompts?.blocked ? 'true' : null}
        onPointerDown=${() => { promptsPress.current = inspectorPrompts ? inspectorPrompts.shown : null; }}
        onClick=${openPrompts}>☰</button>
      <label class="visually-hidden" for="composer-input">Prompt</label>
      <textarea id="composer-input" class="composer-input" rows=${rowsFor(draft)} value=${draft} disabled=${blocked}
        autocomplete="off" autocapitalize="sentences" spellcheck="true"
        placeholder=${guidance} aria-describedby=${guidance ? 'composer-keys' : null}
        onKeyDown=${onKeyDown} onInput=${(e) => target && env.submissions.setDraft(target, e.currentTarget.value)}></textarea>
      <button type="button" class=${cx('button', 'button-primary', 'composer-send')} id="composer-send"
        disabled=${sendDisabled} title=${sendProblem || (desktop ? 'Send (Enter)' : 'Send')} onClick=${send}>Send</button>
    </div>
    ${guidance ? html`<span class="visually-hidden" id="composer-keys">Enter sends. Shift+Enter adds a line.</span>` : null}
    ${promptsSheet ? html`<${PromptsSheet} env=${env} onPick=${pick} onClose=${() => setPrompts(false)} />` : null}
  </div>`;
}
