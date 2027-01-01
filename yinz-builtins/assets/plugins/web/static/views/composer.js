// Bottom composer and submission retry UI, driven by submission.js.
import { KEYS, describeError } from '../api.js';
import { recordView, MOVED_TEXT, STEERED_TEXT, targetKey, UNKNOWN_TEXT } from '../submission.js';
import { APPLE, html, useState, useEffect, useLayoutEffect, useMemo, useRef, cx } from './ui.js';
import { Sheet } from './sheets.js';

function useSubmissions(env) {
  const [, setVersion] = useState(0);
  useEffect(() => env.submissions.subscribe(() => setVersion((v) => v + 1)), []);
}

const SENDING_TEXT = 'Sending… waiting for delivery or prompt confirmation.';
// Two presses closer than this are one press, which must not also confirm or send.
const DOUBLE_PRESS_MS = 500;
// When a button last put text into the prompt box or retried, and gave the box the focus: a
// second press then lands there. An edit resets it.
let insertedAt = -Infinity;
/** Whether a click is a finger's tap. Focusing a text box then opens the on-screen keyboard. */
const tapped = (event) => event?.type === 'click' && event.detail > 0
  && (event.pointerType ? event.pointerType === 'touch' : !window.matchMedia('(pointer: fine)').matches);
const CHORD = APPLE ? 'Cmd+Enter' : 'Ctrl+Enter';
// For a browser that does not store the choice below.
let sendKeyChoice = null;

/** Whether Enter or a chord sends: one choice for this browser. Enter is the default. */
export function useSendKey(env) {
  const read = () => (env.local.get(KEYS.sendKey).value ?? sendKeyChoice) === 'chord' ? CHORD : 'Enter';
  const [key, setKey] = useState(read);
  useEffect(() => {
    // Another tab changed it.
    const changed = (event) => { if (event.key === KEYS.sendKey || event.key === null) setKey(read()); };
    window.addEventListener('storage', changed);
    return () => window.removeEventListener('storage', changed);
  }, []);
  function toggle() {
    sendKeyChoice = key === 'Enter' ? 'chord' : 'enter';
    env.local.set(KEYS.sendKey, sendKeyChoice);
    setKey(key === 'Enter' ? CHORD : 'Enter');
  }
  return [key, toggle];
}

// The rows of a read-only recovery box. The prompt box follows its own text (.composer-grow).
function rowsFor(text) {
  const lines = (text.match(/\n/g) || []).length + 1;
  const wrapped = Math.ceil(text.length / 40);
  return Math.max(1, Math.min(8, Math.max(lines, wrapped)));
}

function preview(text) {
  const t = String(text || '').replace(/\s+/g, ' ').trim();
  return t.length > 140 ? `${t.slice(0, 140)}…` : t;
}

/** All of a text that is in no box, so it can be read before it is discarded. */
function FullText({ text }) {
  return html`<p class="submission-text submission-full" tabindex="0">${text}</p>`;
}

// A pause in typing this long asks the host, which searches every stored prompt.
const FILTER_DELAY_MS = 120;
// The host refuses a URL query over 2048 bytes. A character can encode to nine.
const FILTER_LENGTH = 200;

/** The words of a filter. The host looks for each of them too, in any order. */
function wordsOf(filter) {
  return filter.toLowerCase().split(/\s+/).filter(Boolean);
}

/** A listed prompt on one line. The host sends a long one as a `preview` without its `text`. */
function lineOf(prompt) {
  return (prompt.text ?? prompt.preview).replace(/\s+/g, ' ').trim();
}

/** `text` with the filter's words marked. One letter would mark most of it. */
function Marked({ text, words }) {
  const long = words.filter((word) => word.length > 1).sort((a, b) => b.length - a.length);
  if (!long.length) return text;
  const found = new RegExp(`(${long.map((word) => word.replace(/[\\^$.*+?()[\]{}|]/g, '\\$&')).join('|')})`, 'gi');
  return text.split(found).map((part, i) => i % 2 ? html`<mark>${part}</mark>` : part);
}

/**
 * Past prompts with a live filter. The host returns only the newest matches, so each
 * filter asks again. Until it answers, or if it fails, the prompts already here are filtered.
 * A long prompt is listed by a preview, and choosing it loads the rest. Both requests belong
 * to the picker: closing its sheet or inspector tab, or switching agents, aborts them. Rows are
 * keyed by prompt, so an answer cannot put another one under a press or the focus.
 * `target` is set where its prompt box stays in reach: text put there while a prompt loads
 * withdraws the choice, as a new filter does.
 */
export function PromptsPicker({ env, target = null, onPick, autofocus = true }) {
  // `query` is the filter that `error`, or else `prompts`, answers. `newest` is the last
  // unfiltered answer, which a search must not discard. `more` tells of older matches.
  const [state, setState] = useState({ query: null, prompts: [], newest: [], more: false, error: null });
  const [filter, setFilter] = useState('');
  // The long prompt that was chosen: { id }, and then { id, error } if it did not load.
  const [chosen, setChosen] = useState(null);
  const input = useRef(null);
  const list = useRef(null);
  // The prompt that loads: { controller, draft }, with the draft it was chosen over.
  const reading = useRef(null);
  // The agent can start a new conversation while a prompt loads.
  const picked = useRef(onPick);
  picked.current = onPick;
  const box = useRef(target);
  box.current = target;
  const boxText = () => box.current ? env.submissions.get(box.current).draft : '';
  const query = filter.trim();
  const words = useMemo(() => wordsOf(query), [query]);
  const loading = state.query !== query;
  const error = chosen?.error ?? (loading ? null : state.error);
  useEffect(() => {
    const controller = new AbortController();
    const read = () => env.api.get(`/api/prompts${query ? `?query=${encodeURIComponent(query)}` : ''}`, { signal: controller.signal }).then((r) => {
      if (controller.signal.aborted) return;
      if (!r.ok) {
        setState((last) => ({ ...last, query, error: describeError(r) }));
        return;
      }
      const prompts = Array.isArray(r.data?.prompts) ? r.data.prompts.filter((p) => typeof (p?.text ?? p?.preview) === 'string') : [];
      setState((last) => ({ query, prompts, newest: query ? last.newest : prompts, more: r.data?.more === true, error: null }));
    });
    const timer = query ? setTimeout(read, FILTER_DELAY_MS) : null;
    if (!query) read();
    return () => { clearTimeout(timer); controller.abort(); };
  }, [query]);
  useEffect(() => {
    // Sending empties the box, which leaves nothing that the prompt could overwrite.
    const unsubscribe = env.submissions.subscribe(() => {
      const text = boxText();
      if (reading.current && text.trim() && text !== reading.current.draft) withdraw();
    });
    return () => { unsubscribe(); reading.current?.controller.abort(); };
  }, []);
  const shown = useMemo(() => {
    if (!loading && !state.error) return state.prompts;
    const newest = new Set(state.newest.map((p) => p.id));
    const loaded = [...state.newest, ...state.prompts.filter((p) => !newest.has(p.id))];
    return loaded.filter((p) => {
      const text = `${lineOf(p)}\n${p.description || ''}`.toLowerCase();
      return words.every((word) => text.includes(word));
    });
  }, [query, state]);

  function withdraw() {
    reading.current?.controller.abort();
    reading.current = null;
    setChosen(null);
  }
  function change(value) {
    withdraw();
    setFilter(value);
  }
  async function choose(prompt) {
    if (chosen?.id === prompt.id && !chosen.error) return;
    withdraw();
    if (typeof prompt.text === 'string') {
      onPick(prompt.text);
      return;
    }
    const controller = new AbortController();
    reading.current = { controller, draft: boxText() };
    setChosen({ id: prompt.id });
    const r = await env.api.get(`/api/prompts/text?id=${encodeURIComponent(prompt.id)}`, { signal: controller.signal });
    if (controller.signal.aborted) return;
    reading.current = null;
    if (r.ok && typeof r.data?.text === 'string') {
      setChosen(null);
      picked.current(r.data.text);
    } else setChosen({ id: prompt.id, error: describeError(r.ok ? { kind: 'malformed' } : r) });
  }
  // Enter and the arrows go from the filter to the results. On a touch screen Enter puts the
  // keyboard away instead, which uncovers them.
  function onFilterKey(event) {
    if (event.isComposing || event.keyCode === 229 || (event.key !== 'Enter' && event.key !== 'ArrowDown')) return;
    event.preventDefault();
    if (event.key === 'Enter' && !window.matchMedia('(pointer: fine)').matches) input.current.blur();
    else list.current.querySelector('.prompt-item')?.focus();
  }
  function onListKey(event) {
    // A held Enter that came from the filter must not also choose.
    if (event.key === 'Enter' && event.repeat) event.preventDefault();
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
    event.preventDefault();
    const items = [...list.current.querySelectorAll('.prompt-item')];
    const next = items.indexOf(document.activeElement) + (event.key === 'ArrowDown' ? 1 : -1);
    if (next < 0) input.current.focus();
    else items[next]?.focus();
  }
  const count = `${shown.length} ${query ? shown.length === 1 ? 'match' : 'matches' : shown.length === 1 ? 'prompt' : 'prompts'}`;
  const busy = chosen && !chosen.error ? 'Loading the prompt…' : !loading ? null : query ? 'Searching…' : 'Loading past prompts…';
  const status = busy ?? (error ? null
    : !shown.length ? query ? 'No matching prompts.' : 'No past prompts yet.'
      : !state.more ? count
        : query ? `Newest ${count}. Add a word to narrow them.` : `Newest ${count}. Filter to search all.`);
  return html`<div class="prompts-picker">
    <div class="prompts-head">
      <div class="prompts-search">
        <label class="visually-hidden" for="prompts-filter">Filter past prompts</label>
        <input type="search" id="prompts-filter" class="input" ref=${input} value=${filter} maxlength=${FILTER_LENGTH}
          data-autofocus=${autofocus ? true : null} placeholder="Filter past prompts"
          autocomplete="off" autocapitalize="off" autocorrect="off" spellcheck="false" enterkeyhint="search"
          onInput=${(e) => change(e.currentTarget.value)} onKeyDown=${onFilterKey} />
        ${filter ? html`<button type="button" class="icon-button" id="prompts-clear" aria-label="Clear filter"
          onClick=${() => { change(''); input.current.focus(); }}>✕</button>` : null}
      </div>
      <div class=${cx('prompts-status', busy && 'loading')} role="status">
        ${busy ? html`<span class="spinner" aria-hidden="true"></span>` : null}<span class="loading-text">${status}</span></div>
      ${error ? html`<p class="error-text" role="alert">${error}</p>` : null}
    </div>
    <ul class="prompt-list" ref=${list} onKeyDown=${onListKey}>
      ${shown.map((p) => html`<li key=${p.id}>
        <button type="button" class="prompt-item" aria-busy=${chosen?.id === p.id && !chosen.error ? 'true' : null} onClick=${() => choose(p)}>
          <span class="prompt-text"><${Marked} text=${lineOf(p)} words=${words} /></span>
          ${p.description ? html`<span class="prompt-desc">${String(p.description)}</span>` : null}
        </button>
      </li>`)}
    </ul>
  </div>`;
}

function PromptsSheet({ env, onPick, onClose, autofocus }) {
  return html`<${Sheet} id="sheet-prompts" title="Past prompts" onClose=${onClose} wide=${true} tall=${true}>
    <${PromptsPicker} env=${env} onPick=${onPick} autofocus=${autofocus} />
  <//>`;
}

/** Put a past prompt in the target's prompt box in place of the draft. */
export function replaceDraft(env, target, text) {
  if (!target) return;
  insertedAt = performance.now();
  env.submissions.replaceDraft(target, text);
}

/**
 * Records written for an earlier identity of this pane, or for an agent that is gone:
 * explicit adopt or discard. A prompt still on its way offers neither, because its
 * text would look unsent.
 */
export function StaleSubmissions({ env, agentId, current, canPrompt, scoped = false, dock = false }) {
  useSubmissions(env);
  const box = useRef(null);
  const hadFocus = !!box.current?.contains(document.activeElement);
  // Discarding can remove its own button. The selected view's tab takes the focus, not
  // another Discard that a held key would press.
  useLayoutEffect(() => {
    if (hadFocus && document.activeElement === document.body) {
      document.querySelector('.detail-header [role="tab"][aria-selected="true"]')?.focus({ preventScroll: true });
    }
  });
  const records = env.submissions.staleRecords(agentId, current);
  if (!records.length) return null;
  return html`<div class=${cx('stale-submissions', dock && 'composer-dock')} ref=${box}>
    ${records.map((rec) => {
      const text = rec.pending ? rec.pending.text : rec.draft;
      const adopted = rec.adopted && current && rec.adopted.session_id === current.session_id && rec.adopted.kind === current.kind;
      const shared = rec.pending && rec.draft === text;
      const edited = rec.pending && rec.draft && !shared;
      const sending = rec.pending?.state === 'sending';
      // Refused while the box held newer text (submission.js).
      const refused = rec.lastFailure?.text;
      return html`<div class="submission-panel submission-incompatible" role=${sending ? 'status' : 'alert'} key=${`${rec.target.kind}|${rec.target.session_id}`}>
        <p class="submission-message">${rec.incompatible ? rec.incompatible.reason
          : sending ? SENDING_TEXT
          : rec.pending ? `${UNKNOWN_TEXT}. The agent is unavailable, so it cannot be retried now.`
            : 'Draft saved for this agent while it is unavailable.'}
          ${rec.incompatible && rec.pending && rec.pending.state === 'unknown' ? ` ${UNKNOWN_TEXT}.` : ''}
          ${rec.incompatible && sending ? ' It is still being sent to the earlier conversation…' : ''}</p>
        ${scoped ? html`${text ? html`<label>${rec.pending ? 'Attempted prompt' : 'Saved draft'}
          <textarea class="composer-input" readonly rows=${rowsFor(text)} value=${text}></textarea>
        </label>` : null}
        ${edited ? html`<label>Edited draft
          <textarea class="composer-input" readonly rows=${rowsFor(rec.draft)} value=${rec.draft}></textarea>
        </label>` : null}
        ${refused ? html`<label>Refused prompt
          <textarea class="composer-input" readonly rows=${rowsFor(refused)} value=${refused}></textarea>
        </label>` : null}`
        : [refused, text, edited && rec.draft].filter(Boolean).map((part) => html`<${FullText} text=${part} />`)}
        <div class="submission-actions">
          ${current && canPrompt && !adopted && !sending ? html`<button type="button" class="button submission-adopt"
            onClick=${() => env.submissions.adopt(rec.target, current)}>Use as a new draft for the current conversation</button>` : null}
          ${adopted ? html`<span class="hint">Copied into the current draft.</span>` : null}
          ${scoped ? html`
            ${rec.pending && rec.pending.state !== 'sending' ? html`<button type="button" class="button"
              onClick=${() => env.submissions.discardUnavailable(rec.target, shared ? 'shared' : 'attempt')}>
              ${shared ? 'Discard shared saved text' : 'Discard attempted prompt'}</button>` : null}
            ${!shared && rec.draft ? html`<button type="button" class="button"
              onClick=${() => env.submissions.discardUnavailable(rec.target, 'draft')}>
              ${edited ? 'Discard edited draft' : 'Discard saved draft'}</button>` : null}
            ${refused ? html`<button type="button" class="button"
              onClick=${() => env.submissions.discardUnavailable(rec.target, 'refused')}>Discard refused prompt</button>` : null}`
            : sending ? null : html`<button type="button" class="button submission-discard-stale"
              onClick=${() => env.submissions.discardSaved(rec.target)}>Discard</button>`}
        </div>
      </div>`;
    })}
  </div>`;
}

// The history entry whose prompt box takes the focus when it can first be used.
let arrival = null;

/**
 * Focus the prompt box of the agent this history entry has just opened, once, unless
 * something else has the focus or the user presses anything first: keys typed before then
 * are lost, and the rest alone could say something else. Desktop only.
 */
export function focusPromptOnArrival() {
  arrival?.drop();
  const presses = ['keydown', 'pointerdown'];
  const drop = () => {
    arrival = null;
    for (const type of presses) document.removeEventListener(type, drop, true);
  };
  arrival = { entry: window.history.state?.yinzIndex, drop };
  for (const type of presses) document.addEventListener(type, drop, true);
}

/**
 * `inspectorPrompts` ({ shown, blocked, toggle }) is set at 720 px and wider: ☰ then
 * toggles the inspector's Prompts tab instead of opening the phone sheet;
 * `blocked` shows it unavailable while a busy inspector task holds the column.
 * `onPromptsSheet` reports whether the phone sheet is mounted. `onEdit` runs as the
 * user writes, `onSend` as a prompt goes out. `seen` returns what the timeline shows,
 * which a queued message is compared with, and `showsQueued` whether it shows that message.
 */
export function Composer({ env, live, target, enabled, onTargetChanged, desktop = false, inspectorPrompts = null, onPromptsSheet, onEdit, onSend, seen, showsQueued = false }) {
  useSubmissions(env);
  // The open sheet of past prompts: { autofocus }.
  const [prompts, setPrompts] = useState(null);
  // The drawer closes on an outside pointerdown, before ☰'s click runs. A
  // pointer click uses the state seen at its pointerdown; a keyboard click
  // (detail 0) reads the live state. Each click consumes the snapshot.
  const promptsPress = useRef(null);
  const [problem, setProblem] = useState(null);
  const [discarding, setDiscarding] = useState(false);
  const [sendKey, toggleSendKey] = useSendKey(env);
  // Why the last press did not send: { key, draft, reason }, or { key, held, at } for a
  // draft that the next press sends.
  const [refusal, setRefusal] = useState(null);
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
    if (state === 'steered') {
      // The queued message shows it in the timeline. The app itself tells about an agent
      // that has left the screen, by name.
      if (!showsQueued && env.onScreen(target.id)) env.toast(STEERED_TEXT);
    } else if (state === 'incompatible' || state === 'command_sent') onTargetChanged(state);
  }
  // Send and Retry turn off or leave once used, which would drop the focus and the
  // next words typed. After a tap, that would open the on-screen keyboard.
  function sent(event) {
    onSend?.();
    if (!tapped(event)) document.getElementById('composer-input')?.focus({ preventScroll: true });
  }
  async function send(event) {
    setProblem(null);
    const confirmed = !!note && !!refusal.held;
    if (rec?.moved && !sendDisabled) {
      const at = performance.now();
      if (!confirmed) {
        setRefusal({ key: targetKey(target), held: event ? 'Send' : sendKey, at });
        return;
      }
      if (event?.detail > 1 || at - refusal.at < DOUBLE_PRESS_MS) return;
    }
    setRefusal(null);
    if (!sendDisabled) sent(event);
    const r = await env.submissions.send(target, { canPrompt: canPrompt && enabled, reason, confirmed, seen: seen?.() });
    if (!r.ok) setProblem(r.reason);
    else settled(r.classification?.state);
  }
  async function retry(event) {
    setProblem(null);
    insertedAt = performance.now();
    sent(event);
    const r = await env.submissions.retry(target, { seen: seen?.() });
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
  function edit(event) {
    if (!target) return;
    insertedAt = -Infinity;
    env.submissions.setDraft(target, event.currentTarget.value);
    onEdit?.();
  }
  function pick(text) {
    setPrompts(null);
    replaceDraft(env, target, text);
    onEdit?.();
  }
  function undoReplace(event) {
    insertedAt = performance.now();
    env.submissions.undoReplace(target);
    onEdit?.();
    if (!tapped(event)) document.getElementById('composer-input')?.focus({ preventScroll: true });
  }
  function putBack() {
    insertedAt = performance.now();
    env.submissions.restoreFailed(target);
    onEdit?.();
    document.getElementById('composer-input')?.focus({ preventScroll: true });
  }
  function openPrompts(event) {
    const press = promptsPress.current;
    promptsPress.current = null;
    // The keyboard would cover half of the list before anything is read.
    if (!inspectorPrompts) setPrompts({ autofocus: !tapped(event) });
    else inspectorPrompts.toggle(event.detail > 0 && press !== null ? press : inspectorPrompts.shown);
  }
  const blocked = !target || !enabled || !canPrompt;
  const sendProblem = target ? env.submissions.sendProblem(target, { canPrompt: canPrompt && enabled, reason }) : 'No live agent.';
  const sendDisabled = blocked || !!sendProblem;
  const promptsSheet = prompts && !blocked;
  // After every render, because the prompt box can become usable long after the page opens.
  useLayoutEffect(() => {
    if (!arrival || !desktop || blocked || arrival.entry !== window.history.state?.yinzIndex) return;
    // The page that is about to be replaced can still render, with the focus in its box.
    if (document.activeElement?.id === 'composer-input') return;
    if (document.activeElement === document.body) document.getElementById('composer-input').focus({ preventScroll: true });
    arrival.drop();
  });
  // Name the recipient where a prompt could be typed for the wrong agent.
  const guidance = desktop && !blocked
    ? `Message ${live?.pane?.trim() ? `[${live.pane}]` : 'this agent'} · ${sendKey} sends` : null;
  // The line lasts until the draft, or what stands in its way, changes.
  const note = !refusal || !target || refusal.key !== targetKey(target) || !draft.trim() ? null
    : refusal.held ? rec.moved && !sendDisabled ? `${MOVED_TEXT} Press ${refusal.held} again to send your draft there.` : null
      : refusal.draft !== draft || refusal.reason !== sendProblem ? null
        : sending ? `This message is not sent yet. Press ${sendKey} again when the last one is delivered.`
          : `Not sent. ${sendProblem}`;
  const undo = !note && !blocked && !!rec.replaced;
  // A failed attempt's own text returns to a blank box. Beside newer text it stays here.
  const failure = view.state === 'incompatible' || (rec?.pending && !rec.lastFailure?.text) ? null : rec?.lastFailure;
  const refused = failure?.text ? html`<p class="hint">This message was not sent. It is kept here because the prompt box has newer text.</p>
    <${FullText} text=${failure.text} />` : null;
  const failureActions = !failure ? null : html`
    ${refused ? html`<button type="button" class="button" id="submission-put-back" disabled=${blocked} onClick=${putBack}>Put the text back</button>` : null}
    <button type="button" class="link-button" onClick=${() => env.submissions.dismissFailure(target)}>${refused ? 'Discard' : 'Dismiss'}</button>`;
  const otherKey = sendKey === 'Enter' ? CHORD : 'Enter';
  const newlineKey = sendKey === 'Enter' ? 'Shift+Enter' : 'Enter';
  useLayoutEffect(() => {
    if (!promptsSheet) return undefined;
    onPromptsSheet?.(true);
    return () => onPromptsSheet?.(false);
  }, [promptsSheet]);

  // Enter sends, unless the user chose the chord, and Shift+Enter inserts a newline.
  // Ctrl+Enter and Cmd+Enter always send, through the same guards; other modifier
  // combinations keep the default.
  function onKeyDown(event) {
    if (event.key !== 'Enter' || event.shiftKey || event.altKey || (event.ctrlKey && event.metaKey)) return;
    // Some IMEs report keyCode 229 while committing text even after compositionend.
    if (event.isComposing || event.keyCode === 229) return;
    if (sendKey !== 'Enter' && !event.ctrlKey && !event.metaKey) return;
    event.preventDefault();
    // The second Enter of a double press on a past prompt, or on Retry, lands here.
    if (event.repeat || performance.now() - insertedAt < DOUBLE_PRESS_MS) return;
    if (!sendDisabled) void send();
    else if (target) setRefusal({ key: targetKey(target), draft, reason: sendProblem });
  }

  return html`<div class="composer" id="composer">
    ${persistence ? html`<p class="submission-panel submission-persistence" id="submission-persistence" role="alert">
      This browser is not saving drafts (${persistence}). Your text is kept on this page only, and sending is blocked if the prompt safety record cannot be saved.</p>` : null}
    ${view.state === 'unknown' && !rec.incompatible ? html`<div class="submission-panel submission-unknown" id="submission-unknown" role="alert">
      <p class="submission-message">${view.message || UNKNOWN_TEXT}</p>
      ${draft === view.text ? html`<p class="submission-text">${preview(view.text)}</p>` : html`<${FullText} text=${view.text} />`}
      <div class="submission-actions">
        <button type="button" class="button button-primary" id="submission-retry" disabled=${!enabled} onClick=${retry}>Retry same submission</button>
        <button type="button" class="button" id="submission-discard" onClick=${() => env.submissions.discard(target)}>Discard</button>
      </div>
    </div>` : null}
    ${view.state === 'incompatible' && target ? html`<div class="submission-panel submission-incompatible" id="submission-incompatible" role="alert">
      <p class="submission-message">${view.message}</p>
      ${[rec.lastFailure?.text, rec.pending?.text].filter((text) => text && text !== draft).map((text) => html`<${FullText} text=${text} />`)}
      <div class="submission-actions">
        <button type="button" class="button" id="submission-reopen" disabled=${!enabled || !canPrompt || rec.pending?.state === 'sending'} onClick=${() => env.submissions.reopen(target)}>Use the text as a new draft</button>
        ${rec.pending || rec.lastFailure || !draft ? html`<button type="button" class="button" id="submission-discard" onClick=${() => env.submissions.discard(target)}>Discard</button>` : null}
      </div>
    </div>` : null}
    ${failure && !failure.notice ? html`<div class="submission-panel submission-failed" id="submission-failed" role="alert">
      <p class="submission-message">${failure.message}</p>
      ${refused}
      ${failure.unconfirmed ? html`<p class="hint">If the agent runs it later, that turn appears in the timeline without a submission.</p>` : null}
      <div class="submission-actions">
        ${failure.unconfirmed ? html`<button type="button" class="button" id="submission-discard-unconfirmed" disabled=${!enabled || discarding}
          onClick=${discardUnconfirmed}>Discard unconfirmed submission</button>` : null}
        ${failureActions}
      </div>
    </div>` : null}
    ${failure?.notice ? html`<div class="submission-panel submission-notice" id="submission-notice" role="status">
      <p class="submission-message">${failure.message}</p>
      ${refused}
      <div class="submission-actions">${failureActions}</div>
    </div>` : null}
    ${sending ? html`<p class=${desktop ? 'visually-hidden' : 'submission-panel submission-sending'} id="submission-sending" role="status">${SENDING_TEXT}</p>` : null}
    ${reason ? html`<p class="composer-reason" id="composer-reason">${reason}</p>` : null}
    ${problem && problem !== sendProblem ? html`<p class="composer-reason error-text" role="alert">${problem}</p>` : null}
    <p class="composer-note" id="composer-note" role="status">${undo
      ? html`The past prompt replaced your draft. <button type="button" class="link-button" id="composer-undo" onClick=${undoReplace}>Undo</button>` : note}</p>
    <div class="composer-row">
      <button type="button" class="icon-button" id="composer-prompts" aria-label="Past prompts" title="Past prompts"
        aria-haspopup=${inspectorPrompts ? null : 'dialog'} aria-controls=${inspectorPrompts ? 'detail-inspector' : null}
        aria-expanded=${inspectorPrompts ? String(inspectorPrompts.shown) : null} disabled=${blocked}
        aria-disabled=${inspectorPrompts?.blocked ? 'true' : null}
        onPointerDown=${() => { promptsPress.current = inspectorPrompts ? inspectorPrompts.shown : null; }}
        onClick=${openPrompts}>☰</button>
      <label class="visually-hidden" for="composer-input">Prompt</label>
      <div class="composer-grow" data-value=${draft}>
        <textarea id="composer-input" class="composer-input" rows="1" value=${draft} disabled=${blocked}
          autocomplete="off" autocapitalize="sentences" spellcheck="true"
          placeholder=${guidance} aria-describedby=${guidance ? 'composer-keys' : null}
          onKeyDown=${onKeyDown} onInput=${edit}></textarea>
      </div>
      <button type="button" class=${cx('button', 'button-primary', 'composer-send')} id="composer-send"
        disabled=${sendDisabled} aria-busy=${sending ? 'true' : null}
        title=${sending ? SENDING_TEXT : sendProblem || (desktop || sendKey !== 'Enter' ? `Send (${sendKey})` : 'Send')}
        onKeyDown=${(event) => { if (event.repeat && event.key === 'Enter') event.preventDefault(); }} onClick=${send}>Send</button>
      ${desktop ? html`<button type="button" class="composer-send-key" id="composer-send-key" onClick=${toggleSendKey}
        onMouseDown=${(event) => event.preventDefault() /* The next Enter belongs to the text. */}
        aria-label=${`${sendKey} sends. Use ${otherKey} instead.`}
        title=${`${sendKey} sends and ${newlineKey} adds a line. Click to send with ${otherKey} instead.`}>
        <span>${sendKey}</span><span>sends</span></button>` : null}
    </div>
    ${guidance ? html`<span class="visually-hidden" id="composer-keys">${sendKey} sends. ${newlineKey} adds a line.</span>` : null}
    ${promptsSheet ? html`<${PromptsSheet} env=${env} onPick=${pick} autofocus=${prompts.autofocus} onClose=${() => setPrompts(null)} />` : null}
  </div>`;
}
