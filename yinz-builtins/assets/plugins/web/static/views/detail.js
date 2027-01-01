// Agent detail (#/a/<id>?run=…&tab=…): Timeline | Term | Details, composer and sheets.
// At 720 px and wider, Details and the agent information live in the Right
// Inspector's Info tab instead, and a tab=details route shows Timeline.
// At 1100 px and wider the center offers Timeline | Term | Split. Split shows
// Timeline and the live Term together, independent of the Inspector.
// The readers, Send keys and Past prompts use its Reader, Keys and Prompts
// tabs there; their sheets remain below 720 px and share the same bodies.
// At 1100 px and wider, Move, Close and Check launch are inspector tasks
// instead of modal sheets; `sheet` stays their single source of truth.
import {
  KEYS, clientTimezone, describeError, freshnessText,
} from '../api.js';
import { ToolsReader, dayStart, timelineContext, timelineRows, toolRecords } from '../timeline.js';
import { Component, h } from '../vendor/preact.module.js';
import { awaitingPrompt, sameTarget, STEERED_TEXT, targetOf, validTarget } from '../submission.js';
import {
  CONNECTING_REASON, agentTabKey, centerView, controlTarget, detailCardGroups, detailHash, detailListRow, inspectorViews, isPeerDetail, isScopedPeer, sectionHash,
  splitBlocked, validGroupId,
} from '../app-route.js';
import {
  html, useState, useEffect, useLayoutEffect, useMemo, useRef, useCallback, usePoller, useNow, usePressed,
  PluginActions, PluginActionScope, ServerHtml, StateBadge, UsageColumn, Banner, Loading, paneTitle, doneText, durationLabel, toneOf, plainClick, cx, FAILED,
} from './ui.js';
import {
  StartSheet, LaunchWait, MoveSheet, CloseSheet, launchChoices, savedLaunch, submitAgentLaunch, useChoices, useSubmitLock,
  validLaunchChoices,
} from './manage.js';
import { Sheet, ConfirmSheet } from './sheets.js';
import { Composer, StaleSubmissions, PromptsPicker, replaceDraft, focusPromptOnArrival, useSendKey } from './composer.js';
import { TermPanel } from './term.js';
import { KeysPad, KeysSheet, KEYS_IDLE, resetKeys } from './keys.js';
import { Inspector, InspectorSkip, InspectorToggle } from './inspector.js';
import { InspectorSection } from './section.js';

const KIND_LABELS = { prompt: 'You', message: 'Agent', result: 'Result', plan: 'Plan', question: 'Question', step: 'Step', summary: 'Summary', tool_call: 'Tool call', tool_result: 'Tool result', tools: 'Tools' };
const PEER_HANDOFF_MS = 10000;
const FIND_AGENT_MS = 5000;
// An answer card showing less than this many pixels counts as out of view.
const ANSWER_EDGE = 48;
// The last row of a message that opens in place, with its button.
const FULL_ROW = 56;
// How long a new permission card ignores clicks that were aimed at the one before it.
const SETTLE_MS = 400;
// How long nobody has typed before a page that must start again does so.
const TYPING_PAUSE_MS = 1000;

/** Whether the end of the answer card, with its buttons and error, can be seen. */
function answerEndInView() {
  const card = document.querySelector('#timeline [data-answer-card]')?.getBoundingClientRect();
  const view = document.getElementById('timeline')?.getBoundingClientRect();
  return !!card && !document.querySelector('.sheet-layer')
    && card.bottom >= view.top + ANSWER_EDGE && card.bottom <= view.bottom + ANSWER_EDGE;
}

// Keyed by live identity and run. Capture the link before ServerHtml replaces
// its descendants, and restore it only if the refreshed header has one match.
class LiveHeaderHtml extends Component {
  getSnapshotBeforeUpdate(previous) {
    if (previous.html === this.props.html) return null;
    return this.base.querySelector('a[href]:focus');
  }

  componentDidUpdate(_props, _state, link) {
    if (!link || link.isConnected || document.activeElement !== document.body) return;
    const matches = [...this.base.querySelectorAll('a[href]')].filter((anchor) =>
      anchor.href === link.href && anchor.textContent === link.textContent &&
      anchor.getAttribute('aria-label') === link.getAttribute('aria-label'));
    if (matches.length === 1) matches[0].focus({ preventScroll: true });
  }

  render(props) {
    return h(ServerHtml, props);
  }
}

function kindLabel(kind) {
  return KIND_LABELS[kind] || (typeof kind === 'string' ? kind : 'Event');
}

// A resize can clamp scrollTop and dispatch scroll before ResizeObserver runs.
// Keep the last reading position until correction, rather than treating that
// browser-generated scroll as a user leaving the bottom. The explicit disclosure
// captures before reflow; other geometry changes use the same scroll memory.
function useScrollLayout(ref, capture, restore, content, layoutKey, beforeResize, present = true) {
  const size = useRef(null);
  const measure = useCallback(() => {
    const el = ref.current;
    if (!el || !size.current || el.clientWidth !== size.current.width || el.clientHeight !== size.current.height) return;
    capture(el);
  }, [capture]);
  const correct = useCallback(() => {
    const el = ref.current;
    if (!el || !el.clientWidth || !el.clientHeight) return;
    restore(el);
    size.current = { width: el.clientWidth, height: el.clientHeight };
    capture(el);
  }, [capture, restore]);
  useLayoutEffect(correct, [content, layoutKey]);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return undefined;
    beforeResize.current = measure;
    const observer = new ResizeObserver(correct);
    observer.observe(el);
    // A font swap can rewrap the articles without resizing the viewport.
    document.fonts.addEventListener('loadingdone', correct);
    return () => {
      observer.disconnect();
      document.fonts.removeEventListener('loadingdone', correct);
      if (beforeResize.current === measure) beforeResize.current = null;
    };
  }, [correct, measure, present]);
  return measure;
}

/** The paragraphs, lists and code blocks of a message in the timeline. */
function blocksOf(node) {
  return [...node.querySelector('.markdown')?.children ?? []];
}

/** Where focus goes when the control that held it leaves the center. */
function focusSelectedTab() {
  document.querySelector('.detail-header [role="tab"][aria-selected="true"]')?.focus({ preventScroll: true });
}

function pendingPrompt(live) {
  return live?.pending_permission || live?.pending_question;
}

function promptIdentity(live) {
  const prompt = pendingPrompt(live);
  return live?.ref && prompt ? JSON.stringify([live.ref.id, live.ref.kind, live.ref.session_id,
    live.run, prompt.token]) : null;
}

// Answers not sent yet, by prompt identity, so opening another agent keeps them.
// They stay in memory only, because a question can ask for a secret. A submitted answer
// leaves an empty draft: its page can open again before a read shows the prompt closed.
const questionDrafts = new Map();
// The prompts with an answer on its way. The page that sent it can close first.
const answersInFlight = new Set();
const MAX_QUESTION_DRAFTS = 20;
const NO_ITEMS = [];

function keepQuestionDraft(draft) {
  questionDrafts.delete(draft.key);
  const touched = draft.phase !== 'editing' || draft.answers?.some((answer) => answer.choices.length || answer.text);
  if (!touched) return;
  questionDrafts.set(draft.key, draft);
  if (questionDrafts.size > MAX_QUESTION_DRAFTS) questionDrafts.delete(questionDrafts.keys().next().value);
}

function answered(answer) {
  return !!answer.choices.length || !!answer.text?.trim();
}

/**
 * Whether a click on an answer card's buttons was aimed at them. Consecutive requests put
 * their buttons in the same place, and a card mounts anew for each, so a click just after it
 * appears was aimed at what was there before. The keyboard still answers at once: focus never
 * moves onto these buttons by itself. A press on Latest or Needs your answer, which `moves`
 * counts, also brings the buttons under the pointer.
 */
function useSettledAnswer(moves) {
  const [settledMoves, setSettledMoves] = useState(null);
  const settled = settledMoves === moves;
  const [early, setEarly] = useState(false);
  const note = useRef(null);
  useEffect(() => {
    const timer = setTimeout(() => setSettledMoves(moves), SETTLE_MS);
    return () => clearTimeout(timer);
  }, [moves]);
  useLayoutEffect(() => { if (early) note.current?.scrollIntoView({ block: 'nearest' }); }, [early]);
  return {
    settled,
    /** Whether this click came too early. If so, the note says why nothing happened. */
    drops(event) {
      const dropped = !settled && event.detail > 0;
      setEarly(dropped);
      return dropped;
    },
    note: html`<span class="permission-early" role="status" ref=${note}>${early ? 'This request just appeared. Read it, then press again.' : null}</span>`,
  };
}

function QuestionForm({ group, draft, changeDraft, submit, stale, moves }) {
  const { answers, phase } = draft;
  // Answers kept from an earlier visit leave Submit ready as soon as the form returns.
  const { settled, drops, note } = useSettledAnswer(moves);
  const busy = phase === 'sending';
  const done = phase === 'submitted';
  stale ||= phase === 'checking';
  function update(index, answer) {
    changeDraft({ ...draft, answers: answers.map((old, i) => i === index ? answer : old) });
  }
  function send(event) {
    event.preventDefault();
    if (!busy && !done && !stale) submit(draft);
  }
  // Enter submits a form, so in a field it could send an answer that is not finished: it
  // ticks a checkbox instead, and with Shift, a new line in the composer, it does nothing.
  // An Enter that ends an IME composition stays with the browser.
  function keyDown(event) {
    if (event.key !== 'Enter' || event.isComposing || event.keyCode === 229) return;
    const checkbox = event.target.type === 'checkbox';
    if (checkbox || event.shiftKey || event.repeat) event.preventDefault();
    if (checkbox && !event.repeat) event.target.click();
  }
  if (done) return html`<p role="status" tabindex="-1" data-answer-card>Answer submitted.</p>`;
  const missing = group.questions.filter((_, i) => !answered(answers[i]));
  // One plain choice needs no reminder of what is left.
  const hint = !busy && !stale && missing.length > 0 && (group.questions.length > 1 || missing[0].multiple);
  return html`<form class="question-form timeline-item" onSubmit=${send} onKeyDown=${keyDown} tabindex="-1" data-answer-card
    aria-label="Question from the agent">
    ${group.questions.map((q, i) => {
      const answer = answers[i];
      const type = q.multiple ? 'checkbox' : 'radio';
      return html`<fieldset disabled=${busy || stale} key=${q.id}>
        <legend>${q.header && q.header !== q.question ? html`<small>${q.header}</small>` : null}${q.question}${q.multiple ? html`<small>Choose one or more.</small>` : null}</legend>
        ${q.options.map((choice, j) => html`<label class="question-choice" key=${j}>
          <input type=${type} name=${group.token + i} checked=${answer.choices.includes(j)}
            onChange=${e => update(i, { ...answer, text: q.multiple ? answer.text : null,
              choices: q.multiple ? (e.currentTarget.checked ? [...answer.choices, j] : answer.choices.filter(v => v !== j)) : [j] })} />
          <span>${choice.label}${choice.description ? html`<small>${choice.description}</small>` : null}</span>
        </label>`)}
        ${q.custom ? html`<label class="question-custom">${q.options.length ? 'Other answer' : 'Your answer'}
          <input type=${q.secret ? 'password' : 'text'} autocomplete="off" value=${answer.text || ''}
            onInput=${e => update(i, { ...answer, choices: q.multiple ? answer.choices : [], text: e.currentTarget.value || null })} />
        </label>` : null}
      </fieldset>`;
    })}
    ${draft.error ? html`<p class="error-text" role="alert">${draft.error}</p>` : null}
    ${stale ? html`<p role="status">Checking whether this question is still open…</p>` : null}
    ${hint ? html`<p class="hint question-missing" id="question-missing">Still to answer: ${missing.map((q) => q.header || q.question).join(', ')}</p>` : null}
    <div class="question-actions">
      <button class="button button-primary" type="submit" disabled=${busy || stale || missing.length > 0}
        aria-disabled=${settled ? null : 'true'} aria-describedby=${hint ? 'question-missing' : null}
        onClick=${(event) => { if (drops(event)) event.preventDefault(); }}>
        ${busy ? 'Submitting…' : 'Submit answers'}</button>
      ${note}
    </div>
  </form>`;
}

function escapeBidiControls(text) {
  return (text ?? '').replace(/\p{Bidi_Control}/gu, ch => '\\u' + ch.codePointAt(0).toString(16).toUpperCase().padStart(4, '0'));
}

/** The shell command inside a tool permission's JSON preview, or null. */
function permissionCommand(permission) {
  try {
    const command = JSON.parse(permission.input_preview)?.command;
    return typeof command === 'string' && command.trim() ? command : null;
  } catch {
    return null; // A long preview is truncated, so it is no longer JSON.
  }
}

/** The agent that asks for a permission. A kind can come from a plugin. */
function askerName(live) {
  const kind = live.ref?.kind;
  return kind === 'claude' ? 'Claude' : kind ? escapeBidiControls(kind) : null;
}

function PermissionCard({ permission, asker, draft, submit, stale, moves }) {
  const plan = permission.kind === 'plan';
  // The command leads. The full arguments always follow it.
  const command = plan ? null : permissionCommand(permission);
  const busy = draft.phase === 'sending';
  stale ||= draft.phase === 'checking';
  const { settled, drops, note } = useSettledAnswer(moves);
  const decide = (event, decision) => { if (!drops(event)) submit(draft, decision); };
  if (draft.phase === 'submitted') return html`<p role="status" tabindex="-1" data-answer-card>Decision submitted.</p>`;
  return html`<section class="permission-card timeline-item" aria-labelledby="permission-heading" tabindex="-1" data-answer-card>
    <h3 id="permission-heading">${plan ? 'Review Claude’s plan' : `Allow ${asker ?? 'the agent'} to use ${escapeBidiControls(permission.name)}?`}</h3>
    ${command ? html`<code class="permission-command">${escapeBidiControls(command)}</code>` : null}
    <pre>${escapeBidiControls(plan ? permission.plan : permission.input_preview)}</pre>
    ${draft.error ? html`<p class="error-text" role="alert">${draft.error}</p>` : null}
    <div class="permission-actions">
      <button type="button" class="button" disabled=${busy || stale} aria-disabled=${settled ? null : 'true'}
        onClick=${(event) => decide(event, 'deny')}>${plan ? 'Keep planning' : 'Deny'}</button>
      <button type="button" class="button button-primary" disabled=${busy || stale} aria-disabled=${settled ? null : 'true'}
        onClick=${(event) => decide(event, 'allow')}>${plan ? 'Approve plan in Manual mode' : 'Allow once'}</button>
      ${stale || busy ? html`<p role="status">${busy ? 'Submitting…' : 'Checking whether this request is still open…'}</p>` : null}
      ${note}
    </div>
  </section>`;
}

/** Whether the inspector's Reader holds this timeline item. */
function readsItem(holder, item) {
  return !!holder && holder.item.key === item.key && (holder.type === 'tools') === (item.kind === 'tools');
}

/**
 * A message, a group of tool calls, or the divider that names a day. `onFull` (1100 px and
 * wider) opens a shortened message in place; `full` is what useFullMessages has for it.
 */
function TimelineItem({ api, item, notes, onTools, onEvent, active = false, blocked = false, full = null, onFull = null }) {
  if (item.day) return html`<div class="timeline-day">${item.day}</div>`;
  // The day is on the divider. The full date stays one hover away.
  const time = item.time ? html`<span class="event-time" title=${item.clock === item.time ? null : item.time}>${item.clock}</span>` : null;
  const current = active ? 'true' : null;
  // A busy inspector task keeps the Reader from replacing it.
  const unavailable = blocked ? 'true' : null;
  if (item.kind === 'tools') {
    const n = Number.isInteger(item.tool_calls) ? item.tool_calls : 0;
    return html`<div class=${cx('timeline-item', 'tools-item', active && 'timeline-item-active')} data-key=${item.key}>
      <button type="button" class="tools-group" onClick=${() => onTools(item)} disabled=${!item.request} aria-current=${current} aria-disabled=${unavailable}
        aria-label=${`Show ${n} tool calls${item.time ? ` from ${item.time}` : ''}`}>
        <span class="tools-glyph" aria-hidden="true">⚙</span> tools ×${n}
        ${time}
      </button>
    </div>`;
  }
  return html`<article class=${cx('timeline-item', 'event', `kind-${/^[a-z_]{1,32}$/.test(item.kind || '') ? item.kind : 'other'}`,
    active && 'timeline-item-active')} data-key=${item.key}>
    <div class="event-meta"><span class="event-kind">${kindLabel(item.kind)}</span>${time ? html` ${time}` : null}</div>
    ${notes?.map(({ key, owner, text, badge }) => html`<aside class=${cx('timeline-note', badge && 'badge')} key=${key}>
      <strong>${owner.label}</strong> ${text}
    </aside>`)}
    ${notes?.length ? html`<${PluginActions} api=${api} items=${notes} />` : null}
    <${ServerHtml} html=${onFull && full?.open ? full.html : item.html} class="event-body" />
    ${onFull && full?.error ? html`<p class="error-text" role="alert">${full.error}</p>` : null}
    ${item.truncated && onFull ? html`<button type="button" class="link-button event-expand" aria-busy=${full?.loading ? 'true' : null}
      aria-disabled=${full?.loading ? 'true' : null} onClick=${() => onFull(item)}>${full?.open ? 'Show less' : 'Show the full message'}</button>` : null}
    ${item.truncated ? html`<button type="button" class="link-button event-read" aria-current=${current}
      aria-disabled=${unavailable} onClick=${() => onEvent(item)}>${onFull ? 'Open in Reader' : 'Read the full message'}</button>` : null}
  </article>`;
}

// Enough to recognize a sent message. The record in submission.js keeps all of it.
const OUTGOING_CHARS = 2000;

/** The user's message until the timeline has it: on its way, queued while the agent works, or taken by the agent. */
function OutgoingItem({ message }) {
  const { text, queued, taken } = message;
  return html`<article class="timeline-item event kind-prompt outgoing" data-outgoing=${taken ? 'sent' : queued ? 'queued' : 'sending'}>
    <div class="event-meta"><span class="event-kind">You</span> · ${taken ? 'Sent' : queued ? 'Queued' : 'Sending…'}</div>
    <p class="outgoing-text">${text.length > OUTGOING_CHARS ? `${text.slice(0, OUTGOING_CHARS)}…` : text}</p>
    ${queued ? html`<p class="hint" role="status">${STEERED_TEXT}</p>` : null}
  </article>`;
}

/**
 * Newest at the bottom. Stays pinned only when already at the bottom; otherwise
 * the first visible item is kept in place (prepends, group splits, reader close)
 * and a "New messages" control appears. More than a screen from the end, a quieter
 * "Latest" control returns there.
 */
function Timeline({ api, items: events, notes, confirmed, agentGone, cardRevision, full = null, live, draft, changeDraft, submit, stale, memory, earlier, loadingEarlier, onEarlier, onTools, onEvent, onRespondInTerminal, loaded, failed = false, waitingForAgent, layoutKey, beforeResize, activeReader = null, readerBlocked = false, answerFocus = null, outgoing = NO_ITEMS }) {
  const group = live?.pending_question;
  const permission = live?.pending_permission;
  // Today's name changes at midnight. An opened or closed message makes a new list too, so
  // the reading position is corrected after it as after any other change of the items.
  const today = dayStart(Date.now());
  const items = useMemo(() => timelineRows(events, today), [events, today, full?.version, notes]);
  const ref = useRef(null);
  const [fresh, setFresh] = useState(false);
  const [hiddenReply, setHiddenReply] = useState(null);
  const [answerHidden, setAnswerHidden] = useState(false);
  const [far, setFar] = useState(false);
  const lastKey = useRef(memory.lastKey);
  const capture = useCallback((el) => {
    // A scroll away from the provisional position belongs to the reader.
    if (memory.pending && el.scrollTop !== memory.pending.top) memory.pending = null;
    const below = el.scrollHeight - el.scrollTop - el.clientHeight;
    memory.atBottom = below < 32;
    if (memory.atBottom) setFresh(false);
    setFar(below > el.clientHeight);
    const top = el.scrollTop;
    // A late reply can be outside both this viewport and the one at the end.
    const reply = cardRevision > memory.seenThrough
      && el.querySelector(`.event[data-key="e${cardRevision}"]`);
    const end = reply && reply.offsetTop + reply.offsetHeight;
    const visible = reply && end > top && reply.offsetTop < top + el.clientHeight;
    if (visible) memory.seenThrough = cardRevision;
    setHiddenReply(reply && !visible && end <= el.scrollHeight - el.clientHeight ? reply : null);
    const card = el.querySelector('[data-answer-card]');
    setAnswerHidden(!!card && (card.offsetTop > top + el.clientHeight - ANSWER_EDGE
      || card.offsetTop + card.offsetHeight < top + ANSWER_EDGE));
    memory.anchor = null;
    for (const node of el.querySelectorAll('[data-key]')) {
      if (node.offsetTop + node.offsetHeight > top) {
        // Inside a long message its paragraph is the place: a new width rewraps all of it.
        const line = el.getBoundingClientRect().top;
        const block = node.offsetTop < top ? blocksOf(node).findIndex((part) => part.getBoundingClientRect().bottom > line) : -1;
        memory.anchor = { key: node.getAttribute('data-key'), offset: node.offsetTop - top,
          block, blockOffset: block < 0 ? 0 : blocksOf(node)[block].getBoundingClientRect().top - line };
        break;
      }
    }
  }, [memory, cardRevision]);
  // Cached rows may be shorter or entirely absent until the first history
  // read. Keep the original anchor separate from those layout captures.
  useLayoutEffect(() => {
    if (!memory.pending || !confirmed) return;
    const { target, position } = memory.pending;
    memory.pending = null;
    // Retarget and archive rebuild clear pending. Agent exit alone leaves the same history.
    const match = agentGone || sameTarget(target, controlTarget(live));
    memory.atBottom = match ? position.atBottom : true;
    memory.anchor = match ? position.anchor : null;
  }, [memory, confirmed, agentGone, live]);
  const restore = useCallback((el) => {
    // Write only when the position must change: assigning scrollTop during a touch
    // drag or fling can stop momentum scrolling.
    if (memory.atBottom) {
      if (el.scrollHeight - el.scrollTop - el.clientHeight > 1) el.scrollTop = el.scrollHeight;
    } else if (memory.anchor) {
      const node = [...el.querySelectorAll('[data-key]')].find((n) => n.getAttribute('data-key') === memory.anchor.key);
      const block = node && blocksOf(node)[memory.anchor.block];
      const place = block ? el.scrollTop + block.getBoundingClientRect().top - el.getBoundingClientRect().top - memory.anchor.blockOffset
        : node ? node.offsetTop - memory.anchor.offset : null;
      const target = place === null ? null : Math.max(0, Math.min(el.scrollHeight - el.clientHeight, place));
      if (target !== null && Math.abs(el.scrollTop - target) > 1) el.scrollTop = target;
    }
    if (memory.pending) memory.pending.top = el.scrollTop;
  }, [memory]);
  useLayoutEffect(() => {
    const last = items.length ? items[items.length - 1].key : null;
    if (!memory.atBottom && lastKey.current !== null && last !== lastKey.current) setFresh(true);
    lastKey.current = last;
    memory.lastKey = last;
  }, [items]);
  // The draft mounts the answer card one render after its prompt arrives, so its
  // key, not the prompt's token, tells a pinned timeline that it grew.
  const measure = useScrollLayout(ref, capture, restore, items, `${layoutKey}|${waitingForAgent}|${!!onRespondInTerminal}|${draft?.key || ''}|${outgoing.map((message) => `${message.submission_id}${message.queued}${message.taken}`)}`, beforeResize);
  // Replace the matching tail preview while the provider request owns the form.
  const preview = group?.questions.map(q => [q.header !== q.question && q.header, q.question,
    ...q.options.map(option => '- ' + option.label)].filter(Boolean).join('\n')).join('\n\n');
  const tail = items.at(-1);
  const [moves, setMoves] = useState(0);
  const form = group && draft ? html`<${QuestionForm} key=${draft.key} group=${group} draft=${draft}
    changeDraft=${changeDraft} submit=${submit} stale=${stale || live.question_unavailable} moves=${moves} />` : null;
  const toBottom = () => {
    const el = ref.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    setMoves((count) => count + 1);
    memory.atBottom = true;
    setFresh(false);
    setFar(false);
  };
  const toReply = () => {
    const el = ref.current;
    el.scrollTop = hiddenReply.offsetTop;
    capture(el);
    hiddenReply.tabIndex = -1;
    hiddenReply.focus({ preventScroll: true });
  };
  // An opened message keeps its start in place, like any item. One that is closed from its
  // end keeps the end, with the pressed button and what follows. A keyboard can also close
  // it from the middle: then the button, which has the focus, must not end up above the view.
  const closed = useRef(null);
  const endOf = (key) => {
    const node = ref.current?.querySelector(`.event[data-key="${key}"]`);
    return node ? { above: node.offsetTop < ref.current.scrollTop, end: node.offsetTop + node.offsetHeight - ref.current.scrollTop } : null;
  };
  const toggleFull = (item) => {
    const was = full.get(item)?.open ? endOf(item.key) : null;
    closed.current = was?.above ? { key: item.key, end: was.end } : null;
    full.toggle(item);
  };
  useLayoutEffect(() => {
    const was = closed.current;
    closed.current = null;
    const now = was && endOf(was.key);
    if (!now) return;
    const el = ref.current;
    const end = was.end < el.clientHeight + FULL_ROW ? was.end : Math.max(now.end, FULL_ROW);
    if (now.end === end) return;
    el.scrollTop += now.end - end;
    capture(el);
  }, [items]);
  // Bring the card into view and focus it as a whole: no answer is preselected.
  const toAnswer = () => {
    const el = ref.current;
    const card = el?.querySelector('[data-answer-card]');
    if (!card) return;
    const bottom = card.offsetTop + card.offsetHeight + 8 - el.clientHeight;
    el.scrollTop = Math.min(card.offsetTop - 8, bottom);
    setMoves((count) => count + 1);
    card.focus({ preventScroll: true });
  };
  // Term's Answer in Timeline lands here once this Timeline has mounted.
  useLayoutEffect(() => {
    if (!answerFocus?.current) return;
    answerFocus.current = false;
    toAnswer();
  });
  // Scrolling, answering or loading the first messages removes the control that did it.
  // Its focus moves to what replaced it: an answer card, or else the selected view's tab.
  // A submitted answer removes the card before the next poll closes the prompt.
  const answerButton = answerHidden && !!draft && draft.phase !== 'submitted';
  const jump = answerButton ? 'answer' : hiddenReply ? 'reply' : fresh ? 'new' : far ? 'latest' : null;
  const active = document.activeElement;
  const cardHadFocus = !!active?.closest?.('[data-answer-card]');
  const answerHadFocus = cardHadFocus || active?.id === 'timeline-answer';
  const controlHadFocus = answerHadFocus || !!active?.closest?.('.new-messages, #timeline-earlier');
  const cardAwaited = useRef(false);
  useLayoutEffect(() => {
    const awaited = cardAwaited.current;
    cardAwaited.current = false;
    const now = document.activeElement;
    // A control disabled while its request runs would drop the focus later.
    if (!(controlHadFocus || awaited) || (now !== document.body && !now.matches(':disabled'))) return;
    // A new prompt has its card one render after it replaces the last one.
    if ((group || permission) && !draft && (answerHadFocus || awaited)) {
      cardAwaited.current = true;
      return;
    }
    // The line that confirms an answer takes over only from the card it replaced.
    const card = awaited || (answerHadFocus && (cardHadFocus || draft?.phase !== 'submitted'))
      ? ref.current?.querySelector('[data-answer-card]') : null;
    if (card) card.focus({ preventScroll: true });
    else focusSelectedTab();
  }, [jump, !!earlier, draft?.key, draft?.phase]);
  return html`<div class="timeline-wrap">
    <div class="timeline-scroll" ref=${ref} onScroll=${measure} id="timeline" aria-live="off">
      ${earlier ? html`<div class="timeline-earlier"><button type="button" class="button" id="timeline-earlier" aria-disabled=${loadingEarlier ? 'true' : null}
        aria-busy=${loadingEarlier ? 'true' : null} onClick=${onEarlier}>Load earlier</button></div>` : null}
      ${loaded && !items.length && !group && !permission && !outgoing.length ? html`<p class="empty">No messages in this run yet.</p>` : null}
      ${loaded ? null : failed ? html`<p class="empty">Could not load this conversation.</p>`
        : html`<${Loading} class="loading-area" label="Loading timeline…" />`}
      ${items.map((item) => form && item === tail && item.kind === 'question' && item.markdown === preview ? null : html`<${TimelineItem} api=${api} key=${item.key} item=${item} notes=${notes?.get(item.revision)} onTools=${onTools} onEvent=${onEvent}
        active=${readsItem(activeReader, item)} blocked=${readerBlocked} full=${full?.get(item)} onFull=${full && toggleFull} />`)}
      ${outgoing.map((message) => html`<${OutgoingItem} key=${`outgoing-${message.submission_id}`} message=${message} />`)}
      ${form}
      ${permission && draft ? html`<${PermissionCard} key=${draft.key} permission=${permission.permission} asker=${askerName(live)}
        draft=${draft} submit=${submit} stale=${stale || live.question_unavailable} moves=${moves} />` : null}
      ${onRespondInTerminal ? html`<div class="timeline-response">
        <button type="button" class="button" onClick=${onRespondInTerminal}>Respond in terminal</button>
      </div>` : null}
      <div class="timeline-response" role="status" aria-live="polite">${waitingForAgent ? html`
        <span class="timeline-spinner" aria-hidden="true"></span>Waiting for agent…
      ` : null}</div>
    </div>
    ${jump === 'answer' ? html`<button key="answer" type="button" class="new-messages new-messages-answer" id="timeline-answer" onClick=${toAnswer}>Needs your answer</button>`
    : jump === 'reply' ? html`<button key="reply" type="button" class="new-messages" id="timeline-reply" onClick=${toReply}>Jump to new reply</button>`
    : jump === 'new' ? html`<button key="end" type="button" class="new-messages" id="timeline-new" onClick=${toBottom}>↓ New messages</button>`
    : jump === 'latest' ? html`<button key="end" type="button" class="new-messages new-messages-latest" id="timeline-latest" onClick=${toBottom}>↓ Latest</button>` : null}
  </div>`;
}

function ReaderBody({ reader, error, loading, kind = null }) {
  if (error) return html`<p class="error-text" role="alert">${error}</p>`;
  if (loading && !reader) return html`<${Loading} label="Loading message…" />`;
  if (!reader) return null;
  return html`<${ServerHtml} html=${reader.html} class=${cx('reader-body', kind === 'prompt' && 'kind-prompt')} />`;
}

const TOOL_STATUS_TONES = { failed: 'danger', denied: 'danger', cancelled: 'warn' };

/** One tool call: what ran, how it ended, its output, and the rest on request. */
function ToolRecord({ record }) {
  const { name, status, time, raw, main, rest, output, error, truncated } = record;
  if (raw !== undefined) return html`<section class="tool-record">
    ${time ? html`<div class="tool-head"><span class="event-time">${time}</span></div>` : null}
    <pre tabindex="0">${escapeBidiControls(raw)}</pre>
  </section>`;
  return html`<section class="tool-record">
    <div class="tool-head">
      <strong class="tool-name">${escapeBidiControls(name)}</strong>
      <span class="tool-status" data-tone=${TOOL_STATUS_TONES[status] ?? null}>${status}</span>
      <span class="event-time">${[durationLabel(record.durationMs), time].filter(Boolean).join(' · ')}</span>
    </div>
    ${main ? html`<code class="tool-argument" tabindex="0">${escapeBidiControls(main)}</code>` : null}
    ${error ? html`<pre class="tool-error" tabindex="0">${escapeBidiControls(error)}</pre>` : null}
    ${output && output !== error ? html`<pre tabindex="0">${escapeBidiControls(output)}</pre>` : null}
    ${rest ? html`<details><summary>${main ? 'Other arguments' : 'Arguments'}</summary><pre>${escapeBidiControls(rest)}</pre></details>` : null}
    ${truncated ? html`<p class="hint">Shortened preview.</p>` : null}
  </section>`;
}

/** One page of tool records. A page without structured events shows the server's rendering. */
/**
 * The loaded pages, oldest first. A call and its result can be on neighbouring pages,
 * so pages with structured events are read together. Others keep the server's HTML.
 */
function ToolsPages({ pages, count }) {
  const parts = useMemo(() => {
    const joined = [];
    for (const page of pages) {
      const events = page.page?.events;
      if (!Array.isArray(events) || !events.length) joined.push({ page });
      else if (joined.at(-1)?.events) joined.at(-1).events.push(...events);
      else joined.push({ events: [...events] });
    }
    return joined.map((part) => part.events ? toolRecords(part.events) : part.page);
  }, [pages, count]);
  // Older pages join at the front, so count from the end to keep the elements in place.
  return parts.map((part, i) => Array.isArray(part)
    ? html`<div class="reader tool-records" key=${parts.length - i}>${part.map((record) => html`<${ToolRecord} key=${record.key} record=${record} />`)}</div>`
    : html`<${ReaderBody} key=${parts.length - i} reader=${part} />`);
}

let readerSerial = 0;

/**
 * What a reader shows, kept by its owner so that a remount (an inspector tab
 * switch, a drawer close or a hand-off to the phone sheet) keeps the item and
 * its loaded pages. `result` and `model` are filled in by the bodies, which set
 * `failed` when the first read fails, so choosing the item again retries it.
 */
function readerHolder(type, item) {
  readerSerial += 1;
  return type === 'tools' ? { id: readerSerial, type, item, model: new ToolsReader(item.request) }
    : { id: readerSerial, type, item, result: null };
}

function readerTitle(holder) {
  const { item } = holder;
  return holder.type === 'tools' ? `Tools ×${item.tool_calls || 0}` : `${kindLabel(item.kind)}${item.time ? ` · ${item.time}` : ''}`;
}

/** The full event. Fetches only what the holder lacks; unmounting aborts. */
function EventReaderBody({ env, holder, tz }) {
  const [, setVersion] = useState(0);
  const [error, setError] = useState(null);
  useEffect(() => {
    if (holder.result) return undefined;
    const controller = new AbortController();
    env.api.read(holder.item.request, tz, { signal: controller.signal }).then((r) => {
      if (controller.signal.aborted) return;
      if (r.ok) holder.result = r.data;
      holder.failed = !r.ok;
      setError(r.ok ? null : describeError(r));
      setVersion((v) => v + 1);
    });
    return () => controller.abort();
  }, [holder]);
  return html`<${ReaderBody} reader=${holder.result} error=${error} loading=${!holder.result && !error} kind=${holder.item.kind} />`;
}

/**
 * Long messages opened in place. The server shortens each message in the timeline; the full
 * one is read on the first press and kept, by run and revision, for this generation of the
 * store: a new run or a rebuilt archive starts without any. Leaving the visit aborts a read.
 */
function useFullMessages({ env, tz, store, visit, memory }) {
  const texts = useMemo(() => new Map(), [store, store?.gen]);
  const latest = useRef(texts);
  latest.current = texts;
  const [version, setVersion] = useState(0);
  const key = ({ request }) => JSON.stringify([request?.run, request?.revision]);
  function set(item, value) {
    // The reader of this message stays where it is, also when the timeline was at its end.
    if (value.html) memory.atBottom = false;
    texts.set(key(item), value);
    setVersion((v) => v + 1);
  }
  async function toggle(item) {
    const known = texts.get(key(item));
    if (known?.loading) return;
    if (known?.html) {
      set(item, { ...known, open: !known.open });
      return;
    }
    set(item, { loading: true });
    const r = await env.api.read(item.request, tz, { signal: visit.signal });
    if (visit.signal.aborted || latest.current !== texts) return;
    const text = r.ok && typeof r.data.html === 'string' ? r.data.html : null;
    set(item, text ? { html: text, open: true } : { error: `Could not load the full message: ${describeError(r.ok ? { kind: 'malformed' } : r)}` });
  }
  return { version, toggle, get: (item) => texts.get(key(item)) };
}

/** Retained tool records, newest page first loaded; older pages on request. */
function ToolsReaderBody({ env, holder, tz }) {
  const reader = holder.model;
  const [, setVersion] = useState(0);
  const [state, setState] = useState({ loading: false, error: null });
  const controller = useRef(null);
  const load = useCallback(async (request) => {
    if (!request || controller.current) return;
    const current = new AbortController();
    controller.current = current;
    setState({ loading: true, error: null });
    const ticket = reader.ticket();
    const r = await env.api.read(request, tz, { signal: current.signal });
    if (current.signal.aborted) return;
    controller.current = null;
    if (r.ok) reader.apply(ticket, r.data);
    holder.failed = !r.ok && !reader.pages.length;
    setState({ loading: false, error: r.ok ? null : describeError(r) });
    setVersion((v) => v + 1);
  }, [reader]);
  useEffect(() => {
    if (!reader.pages.length) load(reader.firstRequest());
    return () => {
      reader.gen += 1;
      controller.current?.abort();
      controller.current = null;
    };
  }, [reader]);
  const next = reader.nextRequest();
  return html`
    ${next ? html`<button type="button" class="button" id="reader-more" aria-disabled=${state.loading ? 'true' : null}
      aria-busy=${state.loading ? 'true' : null} onClick=${() => load(next)}>Load older records</button>` : null}
    <${ToolsPages} pages=${reader.pages} count=${reader.pages.length} />
    ${state.error ? html`<p class="error-text" role="alert">${state.error}</p>` : null}
    ${state.loading && !reader.pages.length ? html`<${Loading} label="Loading tool records…" />` : null}
    ${reader.pages.length ? html`<p class="hint">Bounded previews of retained tool records, 30 per page.</p>` : null}`;
}

const READER_SIZES = [14, 16, 18, 20, 22, 24, 26, 28];

function Reader({ env, holder, tz }) {
  const Body = holder.type === 'tools' ? ToolsReaderBody : EventReaderBody;
  const [font, setFont] = useState(() => env.local.get(KEYS.readerFont).value === 'serif' ? 'serif' : 'sans-serif');
  const [size, setSize] = useState(() => {
    const saved = Number(env.local.get(KEYS.readerSize).value);
    return READER_SIZES.includes(saved) ? saved : 16;
  });
  function sizeButton(step, label, text) {
    const next = READER_SIZES[READER_SIZES.indexOf(size) + step];
    function resize() {
      if (!next) return;
      setSize(next);
      env.local.set(KEYS.readerSize, String(next));
    }
    return html`<button type="button" class="button" aria-label=${label} title=${label}
      aria-disabled=${next ? null : 'true'} onClick=${resize}>${text}</button>`;
  }
  function chooseFont(value) {
    setFont(value);
    env.local.set(KEYS.readerFont, value);
  }
  return html`<div class="reader" data-reader-font=${font} data-reader-size=${size}>
    <div class="segmented reader-controls" role="group" aria-label="Reader font">
      ${sizeButton(-1, 'Decrease font size', 'A−')}
      ${sizeButton(1, 'Increase font size', 'A+')}
      ${[['serif', 'Serif'], ['sans-serif', 'Sans-serif']].map(([value, label]) => html`<button type="button"
        class=${cx('segment', font === value && 'segment-active')} data-reader-font=${value}
        aria-pressed=${String(font === value)} onClick=${() => chooseFont(value)}>${label}</button>`)}
    </div>
    <${Body} key=${holder.id} env=${env} holder=${holder} tz=${tz} />
  </div>`;
}

/** The phone reader sheet. A hand-off from the inspector passes its holder and an opener. */
function ReaderSheet({ env, holder, tz, onClose, inactive, opener, fallbackFocusRef }) {
  return html`<${Sheet} id="sheet-reader" title=${readerTitle(holder)}
    onClose=${onClose} wide=${true} inactive=${inactive} opener=${opener} fallbackFocusRef=${fallbackFocusRef}>
    <${Reader} env=${env} holder=${holder} tz=${tz} />
  <//>`;
}

/** The first line a file link cites, as the server read it, or null. */
function citedLine(link) {
  const line = Number(link.dataset.fileLine);
  return line > 0 ? line : null;
}

// Numbering every line of a longer file makes the preview slow to open and scroll.
const NUMBERED_LINES = 5000;

function FilePreviewSheet({ env, run, path, line, onClose, opener, fallbackFocusRef }) {
  const [result, setResult] = useState(null);
  useEffect(() => {
    const controller = new AbortController();
    env.api.post('/api/file', { run, path }, { signal: controller.signal }).then((response) => {
      if (!controller.signal.aborted) setResult(response);
    });
    return () => controller.abort();
  }, [run, path]);
  const text = result?.data?.text;
  // Each line keeps its newline, so selecting and copying give the file's own text.
  const lines = useMemo(() => typeof text === 'string' ? text.match(/[^\n]*\n|[^\n]+$/g) ?? [] : [], [text]);
  const cited = useRef(null);
  useLayoutEffect(() => { cited.current?.scrollIntoView({ block: 'center' }); }, [lines]);
  const missing = line !== null && lines.length > 0 && line > lines.length;
  // The page renders every second. Reusing the content skips comparing each line.
  const content = useMemo(() => {
    const mark = (text) => html`<span class="file-line file-line-cited" ref=${cited}>${text}</span>`;
    if (lines.length <= NUMBERED_LINES) return html`<pre class="file-preview" tabindex="0">${lines.map((text, i) =>
      i + 1 === line ? mark(text) : html`<span class="file-line">${text}</span>`)}</pre>`;
    if (line === null || missing) return html`<pre class="file-preview" tabindex="0">${text}</pre>`;
    return html`<pre class="file-preview file-preview-plain" tabindex="0">${lines.slice(0, line - 1).join('')}${mark(lines[line - 1])}${lines.slice(line).join('')}</pre>`;
  }, [lines, line]);
  return html`<${Sheet} id="sheet-file" title=${escapeBidiControls(path) + (line === null ? '' : `:${line}`)} onClose=${onClose} wide=${true}
    opener=${opener} fallbackFocusRef=${fallbackFocusRef}>
    ${!result ? html`<${Loading} label="Loading file…" />`
      : typeof text !== 'string' ? html`<p class="error-text" role="alert">${describeError(result.ok ? { kind: 'malformed' } : result)}</p>`
      : text === '' ? html`<p class="empty">This file is empty.</p>`
      : html`${missing ? html`<p class="hint">Line ${line} is past the ${result.data.truncated ? 'part of the file shown here' : 'end of this file'}.</p>` : null}
      ${content}`}
    ${result?.data?.truncated ? html`<p class="hint">Showing the first 256 KiB.</p>` : null}
  <//>`;
}

// The phone menu and the desktop toolbar share one Focus request and its outcomes.
async function focusAgent({ env, live, target, onTargetGone }) {
  const peer = live.current_session === false;
  const r = await env.api.post('/api/agent/focus', { agent: target });
  if (r.code === 'target_changed') {
    env.toast('The agent changed or disappeared.', FAILED);
    onTargetGone();
  } else if (r.ok && r.data?.ok === true) {
    env.toast(peer ? `Desktop switched to session ${live.session}.` : 'Focused on the desktop.');
  } else if (r.status !== 401) {
    env.toast(describeError(r.ok ? { kind: 'malformed' } : r), FAILED);
  }
}

function OverflowSheet({ env, live, target, onClose, onInterrupt, onKeys, onManage, onTargetGone, fallbackFocusRef }) {
  const peer = live.current_session === false;
  function focus() {
    onClose();
    focusAgent({ env, live, target, onTargetGone });
  }
  return html`<${Sheet} id="sheet-overflow" title="Actions" onClose=${onClose} fallbackFocusRef=${fallbackFocusRef}>
    <div class="menu-list">
      <button type="button" class="button menu-item" id="action-focus" disabled=${live.selectable === false} onClick=${focus}>
        <span>Focus on desktop</span>
        ${peer ? html`<span class="menu-sub">switches session to ${String(live.session || '')}</span>` : null}
      </button>
      <button type="button" class="button menu-item" id="action-interrupt" onClick=${() => { onClose(); onInterrupt(); }}>
        <span>Interrupt</span><span class="menu-sub">sends Esc after you confirm</span>
      </button>
      ${onManage ? html`<button type="button" class="button menu-item" id="action-move" onClick=${() => onManage('move')}>Move agent</button>
        <button type="button" class="button menu-item" id="action-dupe" onClick=${() => onManage('dupe')}>Dupe agent</button>
        <button type="button" class="button menu-item" id="action-fork" onClick=${() => onManage('fork')}>Fork agent…</button>
        <button type="button" class="button menu-item" id="action-close" onClick=${() => onManage('close')}>Close agent</button>` : null}
      <button type="button" class="button menu-item" id="action-keys" onClick=${() => { onClose(); onKeys(); }}>Send keys…</button>
    </div>
  <//>`;
}

// Navigations whose focus handoff already ran, so a remounted view keeps focus.
const focusedNavigations = new WeakSet();

const TOOLBAR_CONTROL = 'button[data-roving]';

/** `chosen` is the provider a pending fork starts with. */
function ForkStrip({ env, kind, busy, chosen, tab, onChoose, onRetry, onCancel }) {
  const [choices, retry] = useChoices('fork', (signal) => launchChoices(env, signal), validLaunchChoices);
  const alternatives = choices?.ok ? choices.data.providers.filter((provider) => provider !== kind) : [];
  return html`<div class="action-strip" id="toolbar-fork-strip" role="group" aria-label="Fork to another provider">
    ${!choices ? html`<${Loading} class="action-status" label="Loading providers…" />`
      : !choices.ok ? html`<span class="action-status error-text" role="alert">${describeError(choices)}</span>
        <button type="button" class="link-button" id="toolbar-fork-retry" data-roving tabindex=${tab('toolbar-fork-retry')}
          onClick=${() => { onRetry(); retry(); }}>Retry</button>`
      : !alternatives.length ? html`<span class="action-status">No other providers are available.</span>`
      : alternatives.map((provider, index) => html`<button type="button" class="button action-chip" key=${provider}
        id=${`toolbar-fork-choice-${index}`} data-roving tabindex=${tab(`toolbar-fork-choice-${index}`)} data-provider=${provider}
        aria-disabled=${busy ? 'true' : null} aria-busy=${busy && chosen === provider ? 'true' : null}
        onClick=${() => { if (!busy) onChoose(provider, choices.data.server_instance); }}>${provider}</button>`)}
    <button type="button" class="button" id="toolbar-fork-cancel" data-roving tabindex=${tab('toolbar-fork-cancel')}
      onClick=${onCancel}>Cancel</button>
  </div>`;
}

/** The session a row names, or ''. */
function rowSession(row) {
  return typeof row?.session === 'string' ? row.session : '';
}

/** Focus names the session it switches the desktop to. */
function focusName(row) {
  return row?.current_session === false && rowSession(row) ? `Focus → ${rowSession(row)}` : 'Focus';
}

function PeerNote({ session }) {
  return html`<p class="action-note">${session
    ? `Move, Dupe, Fork and Close belong to session ${session}.`
    : 'Move, Dupe, Fork and Close belong to the peer session.'}</p>`;
}

/**
 * Holds the toolbar's place while an agent is looked up: the same controls, inert and
 * hidden from assistive technology. `row` is the agent's list row, or null.
 */
function ToolbarPlaceholder({ row, peer }) {
  const held = (label, cls) => html`<button type="button" class=${cx('button', cls)} disabled>${label}</button>`;
  return html`<div class="action-bar" aria-hidden="true">
    <div class="toolbar-placeholder">
      <div class="action-group">
        ${held(html`<span class="action-label">${focusName(row)}</span>`, 'action-focus')}${held('Interrupt', 'interrupt-slot')}${held('Send keys')}
      </div>
      ${peer ? null : html`<div class="action-group">
        ${held('Move')}${held('Dupe')}${held(html`Fork <span>▾</span>`)}${held('Close', 'button-danger held-close')}
      </div>`}
    </div>
    ${peer ? html`<${PeerNote} session=${rowSession(row)} />` : null}
  </div>`;
}

/** Holds the prompt box's place meanwhile, and says what the page is waiting for. */
function ComposerPlaceholder({ env, row, desktop }) {
  const [sendKey] = useSendKey(env);
  const target = controlTarget(row);
  // As tall as the box will be with its draft.
  const draft = target ? env.submissions.get(target).draft : '';
  return html`<footer class="composer-dock composer-pending">
    <div class="composer"><div class="composer-row">
      <button type="button" class="icon-button" disabled aria-hidden="true">☰</button>
      <div class="composer-grow" data-value=${draft}>
        <div class="composer-held"><${Loading} label=${`Connecting to ${row?.pane?.trim() ? `[${row.pane}]` : 'the agent'}…`} /></div>
      </div>
      <button type="button" class="button button-primary composer-send" disabled aria-hidden="true">Send</button>
      ${desktop ? html`<span class="composer-send-key" aria-hidden="true"><span>${sendKey}</span><span>sends</span></span>` : null}
    </div></div>
  </footer>`;
}

// Reserve the actual row height, including wrapped controls or a scrollbar.
// CSP disallows inline styles, so the variable leaves with the row's stylesheet.
function useHeaderRowHeight(ref, property, present = true) {
  useLayoutEffect(() => {
    if (!present || !('adoptedStyleSheets' in document)) return undefined;
    const node = ref.current;
    const sheet = new CSSStyleSheet();
    document.adoptedStyleSheets.push(sheet);
    const measure = () => sheet.replaceSync(`#detail-header { ${property}: ${node.getBoundingClientRect().height}px; }`);
    const observer = new ResizeObserver(measure);
    observer.observe(node, { box: 'border-box' });
    measure();
    return () => {
      observer.disconnect();
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter((candidate) => candidate !== sheet);
    };
  }, [present, property]);
}

/**
 * Direct agent actions at 720 px and wider: one tab stop with arrow-key
 * movement. The parent keys this component by agent identity, run and history
 * entry (an implicit preview's own tab push keeps the entry's scope), so an
 * open Fork strip never carries over. An armed Interrupt also ends when focus
 * or a pointer leaves the toolbar. Move, Close and Check launch open sheets
 * below 1100 px and inspector tasks at 1100 px and wider (`tasks`).
 * `escPending` is an Esc on its way to this agent: Interrupt waits for its reply.
 */
function ActionToolbar({ env, live, target, manage, interrupt, escPending, onTargetGone, openTask, tasks, stopRef, hadFocusRef, launch, startLaunch,
  dismissLaunchError, onKeys, keysShown }) {
  const bar = useRef(null);
  const mounted = useRef(true);
  const [armed, setArmed] = useState(false);
  const [strip, setStrip] = useState(false);
  const [focusPending, setFocusPending] = useState(false);
  const [stop, setStop] = useState('toolbar-focus');
  const focusLock = useRef(false);
  const sendLock = useRef(false);
  const nextFocus = useRef(null);
  const focusLabel = focusName(live);
  const unselectable = live.selectable === false;
  const launching = launch?.phase === 'pending';

  useLayoutEffect(() => {
    const node = bar.current;
    return () => {
      mounted.current = false;
      // The parent moves focus on if it falls to <body> with this toolbar.
      hadFocusRef.current = node.contains(document.activeElement);
      if (node.contains(stopRef.current)) stopRef.current = null;
    };
  }, []);

  useHeaderRowHeight(bar, '--action-bar-height');

  // Move focus to a control's replacement, and keep exactly one tab stop.
  useLayoutEffect(() => {
    const node = bar.current;
    const wanted = nextFocus.current && node.querySelector('#' + nextFocus.current);
    nextFocus.current = null;
    const active = document.activeElement;
    if (wanted && (!active || active === document.body || node.contains(active))) wanted.focus();
    const current = node.querySelector(`${TOOLBAR_CONTROL}[tabindex="0"]`);
    // A replacement focused just above has not re-rendered as the stop yet.
    const focused = document.activeElement?.matches?.(TOOLBAR_CONTROL) && node.contains(document.activeElement)
      ? document.activeElement : null;
    const fallback = focused ?? node.querySelector(TOOLBAR_CONTROL);
    stopRef.current = current ?? fallback;
    if (!current && fallback) setStop(fallback.id);
  });

  const tab = (id) => (stop === id ? 0 : -1);
  const focusNext = (id) => { nextFocus.current = id; };

  async function focus() {
    if (unselectable || focusLock.current) return;
    focusLock.current = true;
    setFocusPending(true);
    try {
      await focusAgent({ env, live, target, onTargetGone });
    } finally {
      focusLock.current = false;
      if (mounted.current) setFocusPending(false);
    }
  }

  // A fast reply does not flash the label.
  const [escSlow, setEscSlow] = useState(false);
  useEffect(() => {
    if (!escPending) return undefined;
    const timer = setTimeout(() => setEscSlow(true), 150);
    return () => {
      clearTimeout(timer);
      setEscSlow(false);
    };
  }, [escPending]);

  function arm() {
    if (escPending || sendLock.current) return;
    focusNext('toolbar-interrupt-cancel');
    setArmed(true);
  }

  function disarm() {
    focusNext('toolbar-interrupt');
    setArmed(false);
  }

  // Leaving the toolbar, by focus or by pointer, cancels an armed Interrupt, so
  // a later click on Send Esc is never a stale confirmation. Focus stays put.
  function leave() {
    setStop((value) => value.startsWith('toolbar-interrupt-') ? 'toolbar-interrupt' : value);
    setArmed(false);
  }
  useLayoutEffect(() => {
    if (!armed) return undefined;
    const outside = (event) => { if (!bar.current.contains(event.target)) leave(); };
    document.addEventListener('pointerdown', outside, true);
    return () => document.removeEventListener('pointerdown', outside, true);
  }, [armed]);

  function onFocusOut(event) {
    // A control replaced under focus reports no relatedTarget and stays armed.
    if (armed && event.relatedTarget && !bar.current.contains(event.relatedTarget)) leave();
  }

  function confirmInterrupt(event) {
    // The second click of a double-click never confirms.
    if (event.detail > 1 || sendLock.current) return;
    sendLock.current = true;
    disarm();
    Promise.resolve(interrupt()).finally(() => { sendLock.current = false; });
  }

  function closeStrip() {
    focusNext('toolbar-fork');
    setStrip(false);
  }

  function recover(operation) {
    openTask({ type: operation, agent: target });
  }

  function dupe() {
    if (launching) return;
    if (savedLaunch(env.session)) recover('dupe');
    else startLaunch('dupe');
  }

  function fork() {
    if (strip) closeStrip();
    else if (savedLaunch(env.session)) recover('fork');
    else setStrip(true);
  }

  async function choose(kind, serverInstance) {
    if (launching) return;
    const outcome = await startLaunch('fork', kind, serverInstance);
    // After a failure with a saved launch, the chips could only recover it.
    if (mounted.current && (outcome === 'launched' || outcome === 'recover'
      || (outcome === 'error' && savedLaunch(env.session)))) closeStrip();
  }

  function checkLaunch() {
    if (tasks.busy) return;
    const { operation } = launch;
    focusNext(operation === 'fork' ? 'toolbar-fork' : 'toolbar-dupe');
    dismissLaunchError();
    recover(operation);
  }

  function onKeyDown(event) {
    if (event.key === 'Escape') {
      const inStrip = !!event.target.closest?.('#toolbar-fork-strip');
      if (strip && (inStrip || !armed)) closeStrip();
      else if (armed) disarm();
      else return;
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    const controls = [...bar.current.querySelectorAll(TOOLBAR_CONTROL)];
    const index = controls.indexOf(document.activeElement);
    if (index < 0) return;
    const next = { ArrowRight: controls[(index + 1) % controls.length], ArrowLeft: controls[(index - 1 + controls.length) % controls.length],
      Home: controls[0], End: controls[controls.length - 1] }[event.key];
    if (!next) return;
    event.preventDefault();
    next.focus();
  }

  // A double-click acts once. Its second click can land on a control that has
  // just replaced or moved under the pointer (Cancel, Send keys), so it is dropped.
  function onClickCapture(event) {
    if (event.detail > 1) {
      event.preventDefault();
      event.stopPropagation();
    } else if (event.target.closest?.(TOOLBAR_CONTROL)) {
      // A launch error belongs to the attempt it reports, not to later actions.
      dismissLaunchError();
    }
  }

  function onFocusIn(event) {
    const id = event.target.closest?.(TOOLBAR_CONTROL)?.id;
    if (id) setStop(id);
  }

  const control = (id) => ({ id, 'data-roving': true, tabindex: tab(id) });
  // A task opener names the inspector at 1100 px and wider, and a dialog below.
  const opener = (...types) => tasks.column ? {
    'aria-controls': 'detail-inspector', 'aria-expanded': String(types.includes(tasks.active)),
    'aria-disabled': tasks.busy ? 'true' : null,
  } : { 'aria-haspopup': 'dialog' };
  // With a saved launch, Dupe and Fork open the Check-launch recovery task, so a
  // busy task disables them like the other task openers.
  const recoveryBlocked = tasks.column && tasks.busy && !!savedLaunch(env.session);
  // The pressed button shows a launch's progress. The line that says it is not on
  // screen, because it would push the view tabs down.
  return html`<div class="action-bar" ref=${bar}>
    <div role="toolbar" aria-label="Agent actions" class="action-toolbar" onKeyDown=${onKeyDown} onFocusIn=${onFocusIn}
      onFocusOut=${onFocusOut} onClickCapture=${onClickCapture}>
      <div class="action-group" role="group" aria-label="Live controls">
        <button type="button" class="button action-focus" ...${control('toolbar-focus')} title=${focusLabel === 'Focus' ? null : focusLabel}
          aria-disabled=${unselectable || focusPending ? 'true' : null} aria-busy=${focusPending ? 'true' : null}
          onClick=${focus}><span class="action-label">${focusLabel}</span></button>
        ${armed ? html`<button type="button" class="button interrupt-slot" ...${control('toolbar-interrupt-cancel')}
            aria-describedby="toolbar-interrupt-prompt" onClick=${disarm}>Cancel</button>
          <button type="button" class="button button-danger" ...${control('toolbar-interrupt-confirm')}
            aria-describedby="toolbar-interrupt-prompt" onClick=${confirmInterrupt}>Send Esc</button>
          <span class="visually-hidden" id="toolbar-interrupt-prompt">Send Esc to the agent? It is sent once and not retried.</span>`
        : html`<button type="button" class="button interrupt-slot" ...${control('toolbar-interrupt')}
            aria-disabled=${escPending ? 'true' : null} aria-busy=${escPending ? 'true' : null}
            onClick=${arm}>${escPending && escSlow ? 'Sending…' : 'Interrupt'}</button>`}
        <button type="button" class="button" ...${control('toolbar-keys')} aria-controls="detail-inspector"
          aria-expanded=${String(keysShown)} aria-disabled=${tasks.column && tasks.busy ? 'true' : null}
          onClick=${onKeys}>Send keys</button>
      </div>
      ${manage ? html`<div class="action-group" role="group" aria-label="Agent lifecycle">
        <button type="button" class="button" ...${control('toolbar-move')} ...${opener('move')}
          onClick=${() => openTask({ type: 'move', agent: target })}>Move</button>
        <button type="button" class="button" ...${control('toolbar-dupe')}
          aria-disabled=${launching || recoveryBlocked ? 'true' : null} aria-busy=${launching && launch.operation === 'dupe' ? 'true' : null}
          onClick=${dupe}>Dupe</button>
        <button type="button" class="button" ...${control('toolbar-fork')} aria-expanded=${String(strip)}
          aria-controls=${strip ? 'toolbar-fork-strip' : null} aria-disabled=${recoveryBlocked && !strip ? 'true' : null}
          aria-busy=${launching && launch.operation === 'fork' && !strip ? 'true' : null} onClick=${fork}>Fork <span aria-hidden="true">▾</span></button>
        ${strip ? html`<${ForkStrip} env=${env} kind=${target.kind} busy=${launching} chosen=${launch?.kind} tab=${tab}
          onChoose=${choose} onRetry=${() => focusNext('toolbar-fork')} onCancel=${closeStrip} />` : null}
        <button type="button" class="button button-danger" ...${control('toolbar-close')} ...${opener('close')}
          onClick=${() => openTask({ type: 'close', agent: target })}>Close</button>
      </div>` : null}
    </div>
    ${manage && launching ? html`<p class="visually-hidden" role="status">${launch.operation === 'fork' ? 'Starting a fork…' : 'Starting a duplicate…'}</p>` : null}
    ${manage && launch?.phase === 'error' ? html`<p class="action-status error-text" role="alert">${launch.message}</p>
      ${launch.saved ? html`<button type="button" class="link-button" id="toolbar-check-launch" ...${opener('dupe', 'fork')}
        onClick=${checkLaunch}>Check launch</button>` : null}` : null}
    ${!manage ? html`<${PeerNote} session=${rowSession(live)} />` : null}
  </div>`;
}

const MANAGE_TASKS = ['move', 'close', 'dupe', 'fork'];

// A pending read after a pause is different from a confirmed removal. Keep
// only disclosure and focus keys while waiting, never the old fields.
function PluginCards({ api, groups, identity, detail, origin, remember }) {
  const nodes = useRef(new Map());
  const closed = useRef(new Set());
  const restore = useRef(origin);
  const focused = document.activeElement;
  const card = focused?.closest('.plugin-card');
  if (!groups && nodes.current.size) {
    for (const [publisher, node] of nodes.current) {
      if (!node.open) closed.current.add(publisher);
      if (node === card) restore.current = { publisher, key: focused.dataset.key, href: focused.getAttribute('href') };
    }
  }
  useLayoutEffect(() => {
    const tab = document.getElementById('inspector-tab-info') ?? document.getElementById('tab-details');
    if (groups) {
      for (const publisher of closed.current) {
        const node = nodes.current.get(publisher);
        if (node) node.open = false;
      }
      closed.current.clear();
    }
    const saved = restore.current;
    if (saved) {
      if (document.activeElement === document.body) tab?.focus({ preventScroll: true });
      // Once the user moves on, even returning to the tab is their choice.
      const cancel = () => { restore.current = null; };
      if (document.activeElement !== tab) return cancel();
      if (!groups) {
        const controller = new AbortController();
        for (const event of ['focusin', 'pointerdown', 'keydown']) {
          document.addEventListener(event, cancel, { signal: controller.signal });
        }
        return () => controller.abort();
      }
      restore.current = null;
      const node = nodes.current.get(saved.publisher);
      const link = [...(node?.querySelectorAll('a') ?? [])].find(a =>
        a.dataset.key === saved.key && a.getAttribute('href') === saved.href);
      (link ?? node?.querySelector('summary'))?.focus();
      return;
    }
    // Ordinary keyed updates preserve focus unless a field or publisher left.
    if (!card || document.activeElement !== document.body) return;
    const fallback = card.isConnected ? card.querySelector('summary') : tab;
    (focused.isConnected ? focused : fallback)?.focus();
  });
  return groups?.map(([owner, items]) => {
    const publisher = JSON.stringify([identity, owner.id, owner.registration]);
    return html`<details class="inspector-card plugin-card" key=${publisher} open
      ref=${node => {
        if (node) nodes.current.set(publisher, node);
        else nodes.current.delete(publisher);
      }}>
      <summary class="inspector-heading">${owner.label}</summary>
      <div class="plugin-fields">${items.map(({ key, text, href, badge }) => href
        ? html`<a key=${key} data-key=${key} href=${href} class=${badge ? 'badge' : null}
            onClick=${event => {
              if (plainClick(event)) remember({ detail, publisher, key, href });
            }}>${text}</a>`
        : html`<span key=${key} class=${badge ? 'badge' : null}>${text}</span>`)}</div>
      <${PluginActions} api=${api} items=${items} />
    </details>`;
  });
}

// On Back, wait for a fresh history response before focusing a run link.
// If it vanished or changed owners, the selected tab remains the keyboard stop.
function TimelineLinks({ links, detail, origin, remember, memory, inspectorOpen, pane }) {
  const restore = useRef(origin?.timeline ? origin : null);
  const nav = useRef(null);
  useHeaderRowHeight(nav, '--timeline-links-height', !!links?.length);
  const focused = document.activeElement;
  const hadFocus = nav.current?.contains(focused);
  useLayoutEffect(() => {
    if (hadFocus && document.activeElement === document.body) focusSelectedTab();
    const saved = restore.current;
    if (!saved) return;
    // Pending Split selects a disabled Term tab. Keep focus in the detail
    // pane until a usable selected tab or the original link is available.
    if (document.activeElement === document.body || document.activeElement === pane.current) {
      focusSelectedTab();
      if (document.activeElement === document.body) pane.current.focus({ preventScroll: true });
    }
    const cancel = () => { restore.current = null; };
    if (document.activeElement !== pane.current &&
        !document.activeElement.matches('.detail-header [role="tab"][aria-selected="true"]')) return cancel();
    if (!links) {
      const controller = new AbortController();
      for (const event of ['focusin', 'pointerdown', 'keydown']) {
        document.addEventListener(event, cancel, { signal: controller.signal });
      }
      return () => controller.abort();
    }
    cancel();
    if (detail.run !== saved.detail.run || !sameTarget(detail.target, saved.detail.target)) return;
    const link = [...(nav.current?.querySelectorAll('a') ?? [])].find(a =>
      a.dataset.key === saved.key && a.getAttribute('href') === saved.href);
    link?.focus();
  });
  if (!links?.length) return null;
  return html`<nav class="timeline-links" aria-label="Timeline links" ref=${nav}>
    ${links.map(({ key, href, owner, text, badge }) => html`<a class=${badge ? 'badge' : null}
      key=${JSON.stringify([detail.run, detail.target, key, href])} data-key=${key}
      href=${href} title=${owner.label} onClick=${event => {
        if (plainClick(event)) remember({ detail, key, href, inspectorOpen, timeline: { ...memory } });
      }}>${text}</a>`)}
  </nav>`;
}

function awaitingCardRead(state) {
  return !state || state.paused || state.status === 'idle' ||
    (state.status === 'ok' && state.dataRequestId <= state.pausedRequestId);
}

function chooseTab(route, live) {
  if (route.tab) return route.tab;
  // Timeline answers a permission, plan or question. Any other wait needs the terminal.
  return live && live.state === 'waiting' && !pendingPrompt(live) ? 'term' : 'timeline';
}

export function DetailView({ env, route, implicit, listed, showBack, wide = false, sectionReturn, cardOrigin, groupKey, reportRetarget, storedSource, peerStatus, rejectPeer, verifiedPeer, list, refreshAgents, agentsRequestId, setWaitingForLaunch, inspector = null, reportBusy, onEditStart, waiting = 0, listJump = null, others = null }) {
  const peerRejected = peerStatus === 'rejected';
  const pane = useRef(null);
  const overflowButton = useRef(null);
  // The toolbar keeps toolbarStop on its tab stop. Sheets whose opener has left
  // (a tier change or a toolbar remount) return focus to the current equivalent.
  const toolbarStop = useRef(null);
  const toolbarHadFocus = useRef(false);
  const sheetFallback = useMemo(() => ({
    get current() { return toolbarStop.current ?? overflowButton.current ?? pane.current; },
  }), []);
  const mounted = useRef(true);
  useLayoutEffect(() => () => { mounted.current = false; }, []);
  useLayoutEffect(() => {
    if (cardOrigin?.timeline) return;
    // Below 720 px the control that opened this page left with the last one.
    if (others?.takeFocus() || (others && route.navigation?.pushed && document.activeElement === document.body)) {
      pane.current.focus({ preventScroll: true });
      return;
    }
    // A returning card owns focus in the list, inspector or phone Details.
    if (cardOrigin && !wide && route.tab === 'details') return;
    if (wide && route.navigation?.from === 'section' && route.navigation.position?.card) return;
    // A Timeline opened from a section replaced the control that opened it.
    const fromSection = !implicit && route.navigation?.from === 'section' && !focusedNavigations.has(route.navigation);
    if (fromSection) focusedNavigations.add(route.navigation);
    // A desktop Next keeps focus on the card it opened, for its quick keys.
    const jump = listJump?.current;
    if (!implicit && jump && (jump.hash === window.location.hash || jump.entry === route.entry)) {
      listJump.current = { entry: route.entry };
      return;
    }
    if (!implicit && (fromSection || document.activeElement?.closest('.agent-card'))) pane.current.focus({ preventScroll: true });
  }, [implicit]);
  const scoped = isPeerDetail(route.id);
  const recoverScoped = route.bind && isScopedPeer(route.id);
  const identity = route.bind ? `a:${route.id}:${route.run ? 'run' : 'none'}` : `r:${route.run}`;
  const { store, tz } = useMemo(() => {
    if (!route.run) return { store: null, tz: null };
    const tz = clientTimezone();
    const store = env.timelines.open({ run: route.run, agent: route.bind ? route.id : null }, tz);
    return { store, tz };
  }, [identity]);
  const visit = useMemo(() => new AbortController(), [store]);
  const [version, setVersion] = useState(0);
  const bump = () => setVersion((v) => v + 1);
  const [defaultTab, setDefaultTab] = useState(null);
  // The prompt answered on this page, until the agent stops waiting or asks again.
  const [answeredKey, setAnsweredKey] = useState(null);
  const tab = route.tab || defaultTab;
  // A tail request can finish after the user has chosen another tab.
  const currentPage = useRef(null);
  currentPage.current = { tab, implicit };
  const [sheet, setSheet] = useState(null);
  // Move, Close and Dupe/Fork recovery share one submit lock at every width, so
  // a sheet becoming an inspector task (or back) never releases a pending request.
  const taskLock = useSubmitLock();
  // A Dupe, Fork or recovery definitely rejected in the open task:
  // { task, submission, message }. StartSheet remounts at 1100 px, after the
  // saved launch is gone, so the error and attempted fields live here.
  const [taskRejection, setTaskRejection] = useState(null);
  const sheetRef = useRef(sheet);
  sheetRef.current = sheet;
  // Builtin tabs belong to this detail visit. A plugin selection can follow
  // the next agent, but only after its own live reads confirm the match.
  const [inspectorTab, setInspectorTab] = useState(() => inspector?.pluginTab.current ?? 'info');
  const [inspectorReader, setInspectorReader] = useState(null);
  const [keysPad, setKeysPad] = useState(KEYS_IDLE);
  const keysLock = useRef(false);
  const [promptsSheet, setPromptsSheet] = useState(false);
  const [pendingLaunch, setPendingLaunch] = useState(null);
  // A toolbar Dupe or Fork in flight. It lives here, not in the keyed toolbar,
  // so its reply applies under the same conditions as StartSheet's.
  const [inlineLaunch, setInlineLaunch] = useState(null);
  // The agent an Esc is on its way to. The toolbar can remount before the reply.
  const [escTarget, setEscTarget] = useState(null);
  const launchLock = useRef(false);
  const launchContext = useRef(null);
  const entry = window.history.state?.yinzIndex;
  // The implicit preview's own tab switch pushes a history entry. The toolbar
  // and a toolbar launch carry across that push, as they do across a replaced
  // hash on a detail route; any other entry change starts a new scope.
  const tabPush = useRef(null);
  const actionScope = useRef({ entry, id: 0 });
  if (actionScope.current.entry !== entry) {
    const previous = actionScope.current;
    const push = tabPush.current;
    const carried = push !== null && push.from === previous.entry && push.to === entry;
    actionScope.current = { entry, id: carried ? previous.id : previous.id + 1 };
    tabPush.current = null;
  }
  const actionEntry = actionScope.current.id;
  useLayoutEffect(() => {
    if (pendingLaunch && pendingLaunch.entry !== entry) setPendingLaunch(null);
    if (inlineLaunch && inlineLaunch.scope !== actionEntry) setInlineLaunch(null);
    // Move, Close and Dupe/Fork recovery carry the action scope, so they survive
    // the implicit preview's own tab push, as the toolbar does.
    if (sheet && Object.hasOwn(sheet, 'scope')) {
      if (sheet.scope !== actionEntry) setSheet(null);
    // A reader under a file preview has no entry and survives, as it does alone.
    } else if (sheet && Object.hasOwn(sheet, 'entry') && sheet.entry !== entry) setSheet(sheet.type === 'file' ? sheet.returnTo : null);
  }, [entry]);
  const [informationOpen, setInformationOpen] = useState(false);
  const beforeResize = useRef(null);
  const [retargetNotice, setRetargetNotice] = useState(false);
  const [loadingEarlier, setLoadingEarlier] = useState(false);
  const earlierController = useRef(null);
  const restoreTimeline = cardOrigin?.timeline && cardOrigin.detail.run === store?.run &&
    cardOrigin.detail.target.id === route.id && store?.loaded;
  const memory = useRef(restoreTimeline ? {
    ...cardOrigin.timeline, pending: { target: cardOrigin.detail.target, position: cardOrigin.timeline },
  } : {
    atBottom: true, anchor: null, lastKey: null, seenThrough: (store?.received?.after_revision ?? 1) - 1,
  }).current;
  const lastRef = useRef(null);
  const liveRow = useRef(null);
  const [sending, setSending] = useState(null);
  const [awaitingStatus, setAwaitingStatus] = useState(null);
  const [questionDraft, setQuestionDraft] = useState(null);
  const now = useNow(1000);
  const fullMessages = useFullMessages({ env, tz, store, visit, memory });

  useLayoutEffect(() => () => {
    visit.abort();
    earlierController.current?.abort();
  }, [visit]);

  function applyHistory(ticket, page) {
    return env.timelines.apply(store, tz, ticket, page);
  }

  const clearAwaitingStatus = useCallback((confirmation) => {
    setAwaitingStatus((current) => current === confirmation ? null : current);
  }, []);

  function observePeerActivity(row) {
    const snapshot = awaitingStatus?.peerActivity;
    if (!snapshot || !sameTarget(controlTarget(row), awaitingStatus.scope.target)) return;
    const hookAt = row.last_hook_at_ms;
    const stateChanged = typeof row.state === 'string' && row.state !== snapshot.state;
    const newerHook = Number.isFinite(hookAt) && hookAt > (snapshot.lastHookAtMs ?? -Infinity);
    if (stateChanged || newerHook) {
      clearAwaitingStatus(awaitingStatus);
    }
  }

  function finishStatusPoll(signal, result, row) {
    // Each request captures the confirmation it can acknowledge when it starts.
    if (!awaitingStatus || signal.aborted) return;
    if (!awaitingStatus.peerActivity || !result.ok) clearAwaitingStatus(awaitingStatus);
    else observePeerActivity(row);
  }

  const revision = listed?.last_reply?.revision;
  const cardRevision = listed?.run === store?.run && Number.isSafeInteger(revision) ? revision : null;
  // Keep the cursor and card as they were when the last successful read began.
  const lastRead = useRef(null);
  const [tail, refreshTail] = usePoller({
    key: identity,
    enabled: !!store,
    freshOnResume: route.bind && env.config.sections.length > 0,
    intervalMs: env.config.poll.tail_ms,
    env,
    run: async ({ signal }) => {
      for (;;) {
        // Only a read that starts after the last answer settled can tell its effect.
        const confirmation = questionDraft?.phase === 'checking' && !answersInFlight.has(questionDraft.key) ? questionDraft : null;
        const startedAt = performance.now();
        const ticket = store.ticket(store.loaded ? 'received' : 'latest');
        let r = await env.api.read(store.refreshRequest(), tz, { signal });
        if (signal.aborted || visit.signal.aborted) return r;
        let row;
        if (r.ok && !env.api.stale(r)) {
          const previous = store.meta.live && store.meta.live.ref;
          const applied = applyHistory(ticket, r.data);
          if (applied.applied) {
            row = store.meta.live;
            if (applied.rebuild) {
              memory.pending = null;
              bump();
              continue; // Read the recreated archive from its initial page now.
            }
            lastRead.current = { store, startedAt, cardRevision, ticket };
            // The opening snapshot is history, even when the card loads later.
            if (ticket.kind === 'latest' || applied.retargeted) memory.seenThrough = (store.received?.after_revision ?? 1) - 1;
            if (confirmation && !row?.question_unavailable && promptIdentity(row) === confirmation.key) {
              setQuestionDraft(current => current === confirmation ? { ...current, phase: 'editing' } : current);
            }
            if (applied.retargeted) onRetarget(previous);
            bump();
          } else if (applied.reason === 'malformed') {
            r = { ok: false, kind: 'malformed' };
          }
        }
        finishStatusPoll(signal, r, row);
        return r;
      }
    },
  });

  // Recheck after each successful page. A repeated inclusive cursor waits for normal polling.
  const after = store?.received?.after_revision;
  const ready = store?.confirmed && tail?.status === 'ok' && !tail.loading && !tail.paused;
  useLayoutEffect(() => {
    if (!ready || !cardRevision || cardRevision < (after ?? 1) || env.visibility.isHidden()) return;
    const read = lastRead.current;
    if (read?.cardRevision !== cardRevision || read.ticket.run !== store.run || after > (read.ticket.after ?? 0)) refreshTail();
  }, [ready, store?.run, cardRevision, after, refreshTail]);

  const usesList = !route.run && route.bind;
  // A scoped peer visit must verify its identity with a read started on this visit.
  const verifyAfter = useMemo(() => Math.max(agentsRequestId(), list?.dataRequestId ?? 0), [visit]);
  useEffect(() => {
    if (usesList && recoverScoped && !peerRejected && agentsRequestId() <= verifyAfter) {
      refreshAgents({ afterInflight: true });
    }
  }, [usesList, recoverScoped, visit]);
  const listVerified = usesList && (!recoverScoped || list?.dataRequestId > verifyAfter);
  const listRows = listVerified ? list?.data?.agents : null;
  const listRow = Array.isArray(listRows) ? detailListRow(listRows, route.id, list.data.session) : null;
  // The page starts again once the run is recorded, which takes the prompt box away for a
  // moment. It waits for a pause in the typing.
  const editedAt = useRef(-Infinity);
  useEffect(() => {
    if (implicit || !listRow?.run) return undefined;
    if (document.activeElement?.id === 'composer-input') {
      const wait = editedAt.current + TYPING_PAUSE_MS - performance.now();
      if (wait > 0) {
        const timer = setTimeout(bump, wait);
        return () => clearTimeout(timer);
      }
      focusPromptOnArrival();
    }
    env.replaceHash(detailHash({ id: route.id, run: listRow.run, tab: tab || undefined }));
    return undefined;
  });

  const meta = store ? store.meta : { live: listRow, agent_gone: Array.isArray(listRows) && !listRow };
  const live = route.bind ? meta.live : null;
  liveRow.current = live;
  // A message about this agent can come after its page, on a phone without any list read.
  useLayoutEffect(() => { if (live?.ref?.id && live.title) env.named(live.ref.id, live, { fallback: true }); }, [live?.ref?.id, live?.title]);
  const candidate = controlTarget(live);
  const currentRef = candidate?.id === route.id ? candidate : null;
  // A read-only row can still identify its owner by scoped peer selector or local run.
  const headerOwnerKnown = currentRef || (recoverScoped && live?.detail_id === route.id) ||
    (live?.current_session && live.id === route.id && live.run);
  const headerKey = headerOwnerKnown && !meta.agent_gone && !peerRejected
    ? JSON.stringify([route.id, live.ref?.kind, live.ref?.session_id, live.run, store?.run]) : null;
  const actions = route.bind && !!currentRef && !meta.agent_gone && !peerRejected;
  const timelineLive = actions && live.run === store?.run ? live : null;
  const group = pendingPrompt(timelineLive);
  const needsTerminal = actions && currentRef.kind === 'claude' && live.state === 'waiting'
    && live.wait_needs_a_person && !group;
  const questionKey = group ? promptIdentity(live) : null;
  const shownQuestion = useRef(null);
  useLayoutEffect(() => {
    // A failure still has to be read once the card that shows it is gone.
    if (questionDraft?.error && !questionDraft.told && questionDraft.key !== questionKey) env.toast(questionDraft.error, FAILED);
    // The live agent no longer asks the question this page was showing.
    if (shownQuestion.current !== questionKey && timelineLive) questionDrafts.delete(shownQuestion.current);
    shownQuestion.current = questionKey;
    const kept = questionDrafts.get(questionKey);
    // An answer that was on its way when its page closed is checked before another is sent.
    setQuestionDraft(!questionKey ? null : kept ? { ...kept, phase: kept.phase === 'sending' ? 'checking' : kept.phase } : {
      key: questionKey, token: group.token, phase: 'editing',
      answers: group.questions?.map(q => ({ id: q.id, choices: [], text: null })),
    });
  }, [questionKey, visit]);
  useLayoutEffect(() => {
    if (questionDraft) keepQuestionDraft(questionDraft);
  }, [questionDraft]);
  useLayoutEffect(() => {
    if (peerStatus === 'verifying' && actions) verifiedPeer(route.id);
  }, [peerStatus, actions, route.id]);
  const manage = actions && !scoped && live.current_session === true;
  const unavailable = meta.agent_gone || peerRejected || ((store?.confirmed || listRows) && !currentRef);
  const lookup = store ? tail : usesList ? list : null;
  const stale = lookup && ['offline', 'retrying', 'error'].includes(lookup.status);
  // A successful list from before this visit cannot settle a runless peer's match.
  const awaitingPeer = usesList && recoverScoped && list?.settledRequestId <= verifyAfter;
  const cardsPending = route.bind && !peerRejected && (awaitingPeer || awaitingCardRead(list) || awaitingCardRead(lookup));
  const cardsFresh = actions && !peerStatus && lookup?.status === 'ok' && list?.status === 'ok';
  const cardGroups = cardsPending ? null : cardsFresh ? detailCardGroups(listed, live, store?.run, env.config.sections) : [];
  const pluginCards = () => {
    return html`<${PluginCards} api=${env.api} identity=${headerKey} origin=${cardOrigin?.timeline ? null : cardOrigin} remember=${env.rememberCard}
      detail=${{ target: currentRef, run: store?.run ?? null, tab }}
      groups=${cardGroups} />`;
  };
  const scopedRecovery = recoverScoped && (unavailable || (!currentRef && stale));
  // A bound agent that is neither confirmed nor ruled out keeps a Term placeholder.
  const pending = route.bind && !actions && !unavailable;
  // Its first read is on its way, so nothing here may say yet that it is unavailable.
  const connecting = pending && !stale;
  // A pending header can use the card for display. Only a confirmed read enables actions.
  const shown = live ?? (pending && listed && (listed.run || '') === ((store ? store.run : route.run) || '') ? listed : null);
  const refreshTarget = store ? refreshTail : refreshAgents;
  const [retrying, retry] = usePressed(refreshTarget);

  function onTargetGone() {
    if (scoped) rejectPeer(route.id);
    refreshTarget();
  }

  useEffect(() => {
    if (!actions) {
      setSheet((value) => ['overflow', 'interrupt', 'keys'].includes(value?.type) ? null : value);
      setKeysPad(resetKeys);
    }
  }, [actions]);

  // The toolbar replaces the phone menu and Interrupt confirmation at 720 px and
  // wider. Closing them never confirms, and focus moves to the toolbar.
  useLayoutEffect(() => {
    if (wide) setSheet((value) => ['overflow', 'interrupt'].includes(value?.type) ? null : value);
  }, [wide]);

  // Narrowing below 720 px removes the inspector. An open Reader or Keys tab
  // moves into its phone sheet with its state, unless another sheet is open;
  // the tab, the Reader and an unhanded keys sequence always reset, so a later
  // widening never shows a stale tab beside a phone sheet.
  const lastLayout = useRef(null);
  useLayoutEffect(() => {
    const last = lastLayout.current;
    lastLayout.current = { wide, open: !!inspector?.open, tab: inspectorTab, reader: inspectorReader };
    if (!last?.wide || wide) return;
    let handed = false;
    if (last.open && !sheet && !promptsSheet) {
      if (last.tab === 'keys' && actions) {
        setKeysPad((value) => value.mode === 'instant' ? { ...value, mode: 'sequence', keys: [] } : value);
        setSheet({ type: 'keys', handoff: true });
        handed = true;
      } else if (last.tab === 'reader' && last.reader) {
        setSheet({ type: last.reader.type, item: last.reader.item, holder: last.reader, handoff: true });
      }
    }
    setInspectorTab('info');
    setInspectorReader(null);
    if (!handed) setKeysPad(resetKeys);
  });

  // A tab=details entry opens the inspector to Info (AgentPages), even when the
  // kept DetailView had another tab selected.
  const detailsEntry = !!inspector && route.tab === 'details';
  useLayoutEffect(() => {
    if (detailsEntry) setInspectorTab('info');
  }, [entry, detailsEntry, inspector?.mode]);

  const toolbarKey = wide && actions && currentRef
    ? JSON.stringify([currentRef.id, currentRef.kind, currentRef.session_id, store?.run ?? null, actionEntry]) : null;
  useLayoutEffect(() => {
    if (!toolbarHadFocus.current) return;
    toolbarHadFocus.current = false;
    const active = document.activeElement;
    if (active && active !== document.body) return;
    (toolbarStop.current ?? overflowButton.current ?? pane.current)?.focus({ preventScroll: true });
  }, [toolbarKey]);

  launchContext.current = { entry, scope: actionEntry, manage, currentRef, toolbar: toolbarKey !== null };

  // Move, Close and Dupe/Fork recovery: modal sheets below 1100 px, inspector
  // tasks in the workbench column. A task applies only to the agent, scope and
  // management eligibility it opened with.
  const manageTask = MANAGE_TASKS.includes(sheet?.type) && Object.hasOwn(sheet, 'scope') ? sheet : null;
  const taskValid = !!manageTask && manage && sameTarget(manageTask.agent, currentRef) && manageTask.scope === actionEntry;
  const column = inspector?.mode === 'column';
  const columnTask = column && !inspector.suspended && taskValid ? manageTask : null;
  const tasksBusy = taskLock.busy || !!inspector?.busy;
  // Tab openers wait for a busy column task, and show as unavailable meanwhile.
  const tabsBlocked = column && tasksBusy;
  const tier = !inspector ? 'phone' : column ? 'desktop' : 'split';
  const columnOpen = column && inspector.open;
  const inspectorRef = useRef(inspector);
  inspectorRef.current = inspector;
  // The busy report reaches AgentPages at every tier: a DetailView stays mounted
  // across 720 px, and a reply that settles on the other side must still clear it.
  const reportBusyRef = useRef(reportBusy);
  reportBusyRef.current = reportBusy;
  useLayoutEffect(() => { reportBusyRef.current?.(taskLock.busy); }, [taskLock.busy]);
  useLayoutEffect(() => () => reportBusyRef.current?.(false), []);
  // Each task starts without an earlier attempt's error. The lock itself stays
  // held until a pending reply settles, so no task here submits concurrently.
  useLayoutEffect(() => taskLock.reset(), [manageTask]);
  function openTask(value) {
    const task = { scope: actionEntry, ...value };
    const current = inspectorRef.current;
    if (current?.mode === 'column') {
      if (taskLock.locked() || current.busy || !current.claim()) return;
      setSheet(task);
      current.setOpen(true);
    } else setSheet(task);
  }
  function exitTask() {
    if (!taskLock.locked()) setSheet((value) => MANAGE_TASKS.includes(value?.type) ? null : value);
  }
  // Automatic exit: another scope, a retarget in place or lost management ends a
  // column task. A pending reply keeps the lock until it settles.
  useLayoutEffect(() => {
    if (column && manageTask && !taskValid) setSheet((value) => value === manageTask ? null : value);
  }, [column, manageTask, taskValid]);
  // Opening Start claims the column from an idle task.
  const startClaim = useRef(inspector?.startClaim);
  useLayoutEffect(() => {
    const claimed = startClaim.current !== inspector?.startClaim;
    startClaim.current = inspector?.startClaim;
    if (claimed && column && manageTask && !taskLock.locked()) setSheet((value) => value === manageTask ? null : value);
  }, [inspector?.startClaim]);
  // A task opened in a sheet stays visible when the column takes it over, even
  // where the column starts closed.
  useLayoutEffect(() => {
    if (columnTask && !inspector.open) inspector.setOpen(true);
  }, [!!columnTask, !!inspector?.open]);
  // The column shows Info when a task ends, unless a tab opener ended it.
  const hadColumnTask = useRef(false);
  const keepInspectorTab = useRef(false);
  useLayoutEffect(() => {
    if (hadColumnTask.current && !columnTask && !keepInspectorTab.current) setInspectorTab('info');
    hadColumnTask.current = !!columnTask;
    keepInspectorTab.current = false;
  }, [!!columnTask]);
  // Start (AgentPages) suspends this inspector and keeps its tab. When Start
  // ends in the column, it too returns to Info, unless a tab opener ended it.
  const wasSuspended = useRef(!!inspector?.suspended);
  const keepAfterStart = useRef(false);
  useLayoutEffect(() => {
    const ended = wasSuspended.current && !inspector?.suspended;
    wasSuspended.current = !!inspector?.suspended;
    if (ended && column && !keepAfterStart.current) setInspectorTab('info');
    keepAfterStart.current = false;
  }, [!!inspector?.suspended]);
  useEffect(() => {
    setInlineLaunch((value) => value && !sameTarget(value.agent, currentRef) ? null : value);
  }, [currentRef?.id, currentRef?.kind, currentRef?.session_id]);

  async function startInlineLaunch(operation, kind = null, serverInstance = null) {
    if (launchLock.current || !manage) return 'busy';
    launchLock.current = true;
    const agent = currentRef;
    const launchScope = actionEntry;
    const action = operation === 'fork' ? 'Fork' : 'Dupe';
    const record = { operation, agent, kind, scope: launchScope, phase: 'pending', message: '', saved: false };
    setInlineLaunch(record);
    let outcome = null;
    try {
      let instance = serverInstance;
      if (!instance) {
        const choices = await launchChoices(env);
        if (choices.ok && validLaunchChoices(choices.data)) instance = choices.data.server_instance;
        else outcome = { reply: choices.ok ? { kind: 'malformed' } : choices, launch: null };
      }
      outcome ??= await submitAgentLaunch(env, { operation, agent, kind, serverInstance: instance });
    } finally {
      launchLock.current = false;
    }
    // A rejected launch leaves nothing to check, so it is reported even when the
    // toolbar that started it is gone, unless an open form took the report over.
    const reportDropped = () => {
      if (outcome.rejected && !outcome.handedOver) env.toast(`${action} did not start. ${describeError(outcome.reply)}`, FAILED);
    };
    if (!mounted.current) {
      reportDropped();
      return 'dropped';
    }
    const now = launchContext.current;
    const clear = () => setInlineLaunch((value) => value === record ? null : value);
    // A dropped reply leaves the saved launch for Check launch, as StartSheet does.
    if (now.scope !== launchScope || !now.manage || !sameTarget(agent, now.currentRef)) {
      clear();
      reportDropped();
      return 'dropped';
    }
    if (outcome.recover) {
      clear();
      openTask({ type: operation, agent, scope: now.scope });
      return 'recover';
    }
    if (outcome.launch) {
      clear();
      setPendingLaunch({ launch: outcome.launch, entry: now.entry });
      refreshAgents();
      return 'launched';
    }
    // A failed POST keeps its saved submission: say so, and offer Check launch.
    const saved = !!savedLaunch(env.session);
    const message = saved
      ? `${action} was not confirmed. ${describeError(outcome.reply)} The launch is saved; check it before starting another.`
      : `${action} did not start. ${describeError(outcome.reply)}`;
    if (now.toolbar) {
      setInlineLaunch((value) => value === record ? { ...record, phase: 'error', message, saved } : value);
    } else {
      clear();
      if (!outcome.handedOver) env.toast(message, FAILED);
    }
    return 'error';
  }
  function dismissLaunchError() {
    setInlineLaunch((value) => value?.phase === 'error' ? null : value);
  }
  const scope = useMemo(() => actions && currentRef ? { target: currentRef } : null,
    [actions, store?.run, currentRef?.id, currentRef?.kind, currentRef?.session_id]);

  useLayoutEffect(() => {
    setAwaitingStatus(null);
    setSending(scope && env.submissions.view(scope.target).state === 'sending' ? scope : null);
    if (!scope) return undefined;
    return env.submissions.subscribe((target, classification) => {
      if (!sameTarget(target, scope.target)) return;
      setSending(env.submissions.view(target).state === 'sending' ? scope : null);
      if (['submitted', 'steered'].includes(classification?.state)) {
        const row = liveRow.current;
        if (!sameTarget(controlTarget(row), target)) return;
        const peerActivity = row.current_session === false ? {
          state: row.state,
          lastHookAtMs: row.last_hook_at_ms,
          expiresAt: Date.now() + PEER_HANDOFF_MS,
        } : null;
        setAwaitingStatus({ scope, peerActivity, afterAgentsRequest: agentsRequestId() });
      }
    });
  }, [env.submissions, scope]);

  useLayoutEffect(() => {
    if (!awaitingStatus?.peerActivity || awaitingStatus.scope !== scope) return undefined;
    const timer = setTimeout(() => clearAwaitingStatus(awaitingStatus), awaitingStatus.peerActivity.expiresAt - Date.now());
    return () => clearTimeout(timer);
  }, [awaitingStatus, scope, clearAwaitingStatus]);

  useEffect(() => {
    if (awaitingStatus && awaitingStatus.scope === scope && !env.visibility.isHidden()) refreshTarget();
  }, [awaitingStatus, scope, refreshTarget, env.visibility]);

  useLayoutEffect(() => {
    if (usesList && awaitingStatus && awaitingStatus.scope === scope
        && list?.settledRequestId > awaitingStatus.afterAgentsRequest) {
      finishStatusPoll(visit.signal, { ok: list.status === 'ok' }, listRow);
    }
  }, [usesList, list?.settledRequestId, awaitingStatus, scope]);

  useEffect(() => {
    if (recoverScoped && actions) env.submissions.restoreVerifiedRetry(currentRef);
  }, [recoverScoped, actions, currentRef?.id, currentRef?.kind, currentRef?.session_id]);

  // Text being typed follows the pane to its new conversation. It moves before the
  // prompt box renders, so the box and its caret never change. Text that is not being
  // typed waits in the panel: an empty box sends nothing by accident.
  function followDraft(previous, next) {
    if (scoped || !previous || !next || document.activeElement?.id !== 'composer-input') return;
    if (!env.submissions.followDraft(previous, next)) env.submissions.holdNext(previous, next);
  }
  if (currentRef && lastRef.current && !sameTarget(lastRef.current, currentRef)) followDraft(lastRef.current, currentRef);

  function onRetarget(previousRef) {
    reportRetarget(store.run);
    setRetargetNotice(true);
    memory.pending = null;
    memory.atBottom = true;
    memory.anchor = null;
    if (!scoped && previousRef && validTarget(previousRef)) {
      followDraft(targetOf(previousRef), controlTarget(store.meta.live));
      env.submissions.markIncompatible(targetOf(previousRef), { reason: 'The agent moved to a new run. This prompt was not sent to it.' });
    }
    if (earlierController.current) earlierController.current.abort();
    setSheet((current) => current?.type === 'file' && !current.returnTo && !current.fromReader ? null : current);
    if (!currentPage.current.implicit) {
      env.replaceHash(detailHash({ id: route.id, run: store.run, tab: currentPage.current.tab, bind: route.bind }));
    }
  }

  // Same-pane replacement (different kind or conversation): disable old records.
  useEffect(() => {
    if (!currentRef) return;
    const previous = lastRef.current;
    if (!scoped) {
      if (previous && !sameTarget(previous, currentRef)) {
        env.submissions.markIncompatible(previous, { replacement: currentRef, reason: 'The agent identity changed. This prompt was not sent to the replacement.' });
      }
      for (const rec of env.submissions.staleRecords(route.id, currentRef)) {
        if (!rec.incompatible) env.submissions.markIncompatible(rec.target, { replacement: currentRef, reason: 'This draft was written for an earlier conversation of this agent.' });
      }
    }
    lastRef.current = currentRef;
  }, [currentRef?.id, currentRef?.kind, currentRef?.session_id]);

  // Default tab once, when the agent state is first known (see chooseTab).
  const known = store ? store.confirmed : !!listRow;
  useEffect(() => {
    // A live link can be read before its agent is found. That does not settle the tab.
    if (!tab && known && (live || !route.bind)) setDefaultTab(chooseTab(route, live));
  }, [known, tab, !!live]);
  // A missing agent can return at any time. It must not replace a Timeline in use.
  const missing = !tab && known && !live && route.bind;
  useEffect(() => {
    if (!missing) return undefined;
    const settle = () => setDefaultTab('timeline');
    const timer = setTimeout(settle, FIND_AGENT_MS);
    const page = pane.current;
    const uses = ['pointerdown', 'wheel', 'keydown'];
    for (const type of uses) page.addEventListener(type, settle, { passive: true });
    return () => {
      clearTimeout(timer);
      for (const type of uses) page.removeEventListener(type, settle);
    };
  }, [missing]);
  const activeTab = tab || 'timeline';
  // Until then Timeline holds back its cached items, because Term may replace it.
  const undecided = !tab && !known && !stale && !unavailable;
  // The wide center has no Details tab, and Term and Split need a live agent. The
  // URL keeps the requested tab, so the view returns when the conditions do.
  const centerTab = centerView(activeTab, { tier, actions, pending });
  const splitReason = tier === 'desktop'
    ? splitBlocked({ actions, connecting }) : null;
  // A fallback that removes the focused pane (Split to Term, Term to Timeline)
  // moves focus to the selected view's tab rather than to <body>.
  const centerPanel = useRef(null);
  const centerHadFocus = !!centerPanel.current?.contains(document.activeElement);
  const centerFocus = useRef({ tab: centerTab, had: false });
  centerFocus.current.had = centerHadFocus;
  // Set by 'Respond in terminal' until Term has opened.
  const terminalFocus = useRef(false);
  useLayoutEffect(() => {
    const { tab: previous, had } = centerFocus.current;
    centerFocus.current.tab = centerTab;
    const terminal = terminalFocus.current && centerTab === 'term' ? centerPanel.current?.querySelector('.xterm-helper-textarea') : null;
    terminalFocus.current = false;
    if (terminal) {
      terminal.focus();
      return;
    }
    if (previous === centerTab || !had) return;
    const active = document.activeElement;
    if (active && active !== document.body) return;
    document.getElementById(`tab-${centerTab}`)?.focus({ preventScroll: true });
  }, [centerTab]);
  function openFile(event) {
    const opener = event.target.closest?.('a[data-file-path]');
    if (!opener) return;
    // File links have no navigable target: never let `href="#"` leave the chat.
    event.preventDefault();
    const path = opener.dataset.filePath;
    // Resolve the reader on screen, which stays under an open preview. The
    // inspector's Reader stays beside it, so its preview returns to nothing.
    const fromReader = !!inspectorReader && !!opener.closest('#inspector-panel-reader');
    const shown = sheet?.type === 'file' ? sheet.returnTo : sheet;
    const returnTo = !fromReader && opener.closest('#sheet-reader') ? shown : null;
    const run = fromReader ? inspectorReader.item?.request?.run : returnTo ? returnTo.item?.request?.run : store?.run;
    if (!path || typeof run !== 'string' || !run) return;
    setSheet({ type: 'file', run, path, line: citedLine(opener), entry, returnTo, opener, fromReader });
  }

  // A fresh local link can accept a click before we know which conversation owns it.
  // Keep that choice on this visit only, and discard it on a missing or changed run.
  const pendingTab = useRef(null);
  useLayoutEffect(() => {
    const choice = pendingTab.current;
    if (!choice || pending) return;
    pendingTab.current = null;
    if (actions && (!choice.run || choice.run === live.run)) {
      env.rememberTab(agentTabKey(route.id, currentRef), choice.tab);
    }
  }, [pending]);

  function setTab(next) {
    // Keep the requested mode even when the current layout falls back from Split.
    if (route.bind && next !== 'details') {
      const key = agentTabKey(route.id, shown?.ref);
      if (pending && !scoped && key === route.id) {
        pendingTab.current = { run: store?.run, tab: next };
      } else {
        pendingTab.current = null;
        env.rememberTab(key, next);
      }
    }
    const navigate = implicit ? env.pushHash : env.replaceHash;
    const push = implicit ? { from: actionScope.current.entry, to: undefined } : null;
    tabPush.current = push;
    terminalFocus.current = false;
    navigate(detailHash({ id: route.id, run: store ? store.run : route.run, tab: next, bind: route.bind }));
    if (push) push.to = window.history.state?.yinzIndex;
  }

  // Writing to a previewed agent opens it: its page then stays when the list changes.
  const claim = implicit
    ? () => env.replaceHash(detailHash({ id: route.id, run: store ? store.run : route.run, tab: tab || undefined, bind: route.bind })) : null;

  function captureNavigation() {
    const entry = window.history.state?.yinzIndex;
    const hash = window.location.hash;
    const navigation = env.navigationVersion();
    return () => env.navigationVersion() === navigation
      && window.history.state?.yinzIndex === entry && window.location.hash === hash;
  }

  function onMove() {
    const stillHere = captureNavigation();
    return () => {
      if (!visit.signal.aborted) {
        setSheet((current) => current === sheet ? null : current);
        if (store) refreshTail();
      }
      if (stillHere() && implicit) {
        env.pushHash(detailHash({ id: route.id, run: store?.run || route.run, tab: activeTab, bind: route.bind }));
      }
      refreshAgents({ afterInflight: true });
      env.toast('Agent moved.');
    };
  }

  const [usage] = usePoller({
    key: `usage:${route.id}`,
    enabled: !!live && route.bind,
    intervalMs: env.config.poll.usage_ms,
    env,
    run: ({ signal }) => env.api.get(`/api/usage?${new URLSearchParams({ agent: route.id })}`, { signal }),
  });

  async function loadEarlier() {
    const request = store && store.earlierRequest();
    if (!request || earlierController.current) return;
    const controller = new AbortController();
    earlierController.current = controller;
    setLoadingEarlier(true);
    const ticket = store.ticket('earlier');
    const r = await env.api.read(request, tz, { signal: controller.signal });
    // This view can outlive the visit, so its button must become usable again.
    if (earlierController.current === controller) {
      earlierController.current = null;
      setLoadingEarlier(false);
    }
    if (visit.signal.aborted || controller.signal.aborted || env.api.stale(r)) return;
    if (r.ok) {
      const result = applyHistory(ticket, r.data);
      if (result.applied || result.displayChanged) bump();
      if (result.displayChanged) refreshTail({ afterInflight: true });
    } else if (r.status !== 401) env.toast(`Could not load earlier messages: ${describeError(r)}`, FAILED);
  }

  // Sending shows the prompt and the reply it starts, wherever the reader had scrolled.
  function toLatest() {
    memory.atBottom = true;
    memory.anchor = null;
    bump();
  }

  async function followLatest() {
    if (!store) return;
    const stillHere = captureNavigation();
    const ticket = store.ticket('latest');
    const r = await env.api.read(store.latestRequest(), tz, { signal: visit.signal });
    if (visit.signal.aborted || env.api.stale(r)) return;
    if (!stillHere()) return;
    if (r.ok) {
      const previous = store.meta.live && store.meta.live.ref;
      const applied = applyHistory(ticket, r.data);
      if (!applied.applied) return;
      observePeerActivity(store.meta.live);
      if (applied.retargeted) onRetarget(previous);
      memory.atBottom = true;
      setTab('timeline');
      bump();
    } else if (!r.ok && r.status !== 401) env.toast(describeError(r), FAILED);
  }

  function openLineage(which) {
    const req = store && store.lineageRequest(which);
    if (!req) return;
    const prior = route.lineage;
    let source = storedSource;
    if (actions) source = { id: route.id, run: store.run };
    else if (prior?.id === route.id && prior.archive === route.run) source = prior;
    const lineage = source && { ...source, archive: req.run };
    env.pushHash(detailHash({ id: route.id, run: req.run, tab: 'timeline', bind: false }), lineage);
  }

  function onCloseSubmit() {
    const stillHere = captureNavigation();
    const groupId = live.location?.group?.id;
    const capturedGroupKey = typeof live.session === 'string' && live.session.trim() && validGroupId(groupId)
      ? JSON.stringify([live.session, groupId]) : groupKey;
    const closed = title;
    return ({ session, group }) => {
      env.toast(`Closed ${closed}.`);
      if (!visit.signal.aborted) setSheet((current) => current === sheet ? null : current);
      const beforeRefresh = agentsRequestId();
      refreshAgents({ afterInflight: true });
      if (stillHere()) {
        const preferredGroupKey = typeof session === 'string' && session.trim() && (group === null || validGroupId(group))
          ? JSON.stringify([session, group]) : capturedGroupKey;
        env.replaceHash('#/', { homeAfter: beforeRefresh, preferredGroupKey });
      }
    };
  }

  async function submitQuestion(draft, decision) {
    if (draft.key !== questionKey || draft.phase !== 'editing' || live.question_unavailable) return;
    const sending = { ...draft, phase: 'sending', error: null };
    setQuestionDraft(sending);
    const { token, answers } = draft;
    const submission = decision ? { token, decision } : { token, answers };
    answersInFlight.add(draft.key);
    const result = await env.api.post('/api/agent/question/answer', { agent: currentRef, run: live.run, submission })
      .finally(() => answersInFlight.delete(draft.key));
    const submitted = result.ok && result.data?.submitted;
    // The card, when in view, shows a failure: a message over its buttons would hide the retry.
    const told = !result.ok && !(shownQuestion.current === draft.key && answerEndInView());
    const next = submitted ? { ...sending, phase: 'submitted', answers: [] }
      : { ...sending, phase: result.code === 'invalid' ? 'editing' : 'checking', error: result.ok ? null : describeError(result), told };
    if (visit.signal.aborted) {
      // The page that sent it is gone, so a message has to say that it was not taken.
      const lost = !submitted && result.status !== 401 && !env.api.stale(result);
      if (questionDrafts.get(draft.key) === sending) keepQuestionDraft({ ...next, told: told || lost });
      if (lost) env.toast(`${title}: ${result.ok ? 'This prompt has closed.' : describeError(result)}`, FAILED);
      return;
    }
    setQuestionDraft(current => current === sending ? next : current);
    if (submitted) setAnsweredKey(draft.key);
    else if (result.ok) env.toast('This prompt has closed.');
    else if (told) env.toast(describeError(result), FAILED);
    if (next.phase !== 'checking') refreshTail({ afterInflight: true });
  }

  useEffect(() => {
    if (questionDraft?.phase === 'checking') refreshTail({ afterInflight: true });
  }, [questionDraft, refreshTail]);

  // Below 720 px the Agents list is hidden and not read. Once this agent no longer
  // needs the user, `others` reads it to offer the next one that does.
  const needed = useRef(false);
  // The prompt closes at once, but the agent can report 'waiting' for a little longer.
  const answeredHere = answeredKey !== null && !questionKey;
  const handled = questionDraft?.phase === 'submitted' || answeredHere || (needed.current && !!live && live.state !== 'waiting');
  useEffect(() => {
    if (answeredKey !== null && (questionKey ? questionKey !== answeredKey : !!live && live.state !== 'waiting')) setAnsweredKey(null);
  }, [answeredKey, questionKey, live?.state]);
  useEffect(() => { needed.current ||= live?.state === 'waiting'; }, [live?.state]);
  useEffect(() => { if (handled) others?.find(); }, [handled, !!others]);

  async function interrupt() {
    if (!actions) return;
    const agent = currentRef;
    setEscTarget(agent);
    env.interrupted(agent, agentsRequestId());
    const r = await env.api.post('/api/agent/keys', { agent, keys: ['esc'] }).finally(() => {
      if (mounted.current) setEscTarget((value) => value === agent ? null : value);
    });
    if (r.status === 409 || r.data?.response?.outcome === 'target_changed') {
      env.toast('The agent changed or disappeared. Esc was not sent.', FAILED);
      onTargetGone();
    } else if (r.ok) env.toast(`Interrupt: ${doneText(r.data?.response, 'Esc sent.')}`, toneOf(r.data?.response));
    else if (r.status !== 401) env.toast(`Interrupt not confirmed: ${describeError(r)} Check the screen before trying again.`, FAILED);
  }

  // A new array only after a store change: the one-second age re-render must not rerun
  // the timeline's anchoring effect.
  const items = useMemo(() => (store ? store.items() : []), [store, version]);
  // The end of the conversation as this page read it. Only a prompt after it can be the
  // message that is sent now.
  const prompts = useMemo(() => items.filter((item) => item.kind === 'prompt').sort((a, b) => a.revision - b.revision), [items]);
  const seen = () => ({ run: store?.run ?? null, prompt: prompts.at(-1)?.revision ?? 0 });
  const queued = scope ? env.submissions.queued(scope.target) : NO_ITEMS;
  // A first read after the confirmation tells a finished agent from one still shown as idle.
  const settled = !stale && live?.state === 'idle' && awaitingStatus?.scope !== scope;
  const stillQueued = (message) => !settled && message.seen?.run === (store?.run ?? null);
  // A message that the agent has taken stays until the timeline is read again. The first one
  // starts the run, so its timeline can only come with that run.
  const readSince = (message) => lastRead.current?.store === store && lastRead.current.startedAt > message.at;
  const stillUnread = (message) => (store ? !readSince(message) : !settled) && !!message.seen
    && (message.seen.run === null || message.seen.run === store?.run);
  const stillOut = (messages) => awaitingPrompt(messages, prompts)
    .filter((message) => message.taken ? stillUnread(message) : stillQueued(message));
  const out = stillOut(queued);
  useEffect(() => {
    if (out.length !== queued.length || out.some((message, i) => message !== queued[i])) env.submissions.settleQueued(scope.target, stillOut);
  });
  const outgoing = out.map((message) => ({ ...message, queued: !message.taken }));
  const pendingSend = scope && env.submissions.get(scope.target).pending;
  if (pendingSend?.state === 'sending') outgoing.push(pendingSend);
  const waitingForAgent = actions && ((scope !== null && sending === scope)
    || (!stale && (live.state === 'busy' || awaitingStatus?.scope === scope)));
  const name = shown && shown.title ? String(shown.title) : store && store.meta.header && store.meta.header.name ? String(store.meta.header.name)
    : scoped ? 'Peer agent' : route.id;
  const title = paneTitle(shown, name);
  const context = timelineContext(shown, meta.header);
  const fullTitle = [title, ...context.map(([, value]) => value)].join(' · ');
  useEffect(() => {
    // The desktop window keeps its attention count while an agent is open.
    const count = tier === 'desktop' && waiting > 0 ? `(${waiting}) ` : '';
    if (!implicit) document.title = `${count}${fullTitle} · ${env.config.title}`;
  }, [fullTitle, implicit, tier, waiting]);

  // Return through history when the entry behind this one is the app's; otherwise
  // replace this entry with the list rather than adding one.
  // A Timeline opened from a section falls back to that section.
  const back = () => {
    if (env.canGoBack()) window.history.back();
    else env.replaceHash(sectionReturn ? sectionHash(sectionReturn.id, sectionReturn.path) : '#/');
  };

  const preview = sheet?.type === 'file' && sheet.entry === entry ? sheet : null;
  const reader = preview ? preview.returnTo : sheet;
  const usageShown = route.bind && (!!live || connecting);
  const usageColumn = () => html`<${UsageColumn} display=${usage && usage.data && usage.data.display}
    loading=${connecting || (route.bind && !!live && !usage?.data && !usage?.error)}
    stale=${!!usage && ['retrying', 'offline', 'error'].includes(usage.status)}
    error=${usage && !usage.data && usage.error ? describeError(usage.error) : null} />`;
  const headerHtml = store && store.meta.header_html;
  const headerMarkup = () => html`<${headerKey ? LiveHeaderHtml : ServerHtml} key=${headerKey}
    html=${headerHtml} class="header-html" id="detail-header-html" />`;
  const noRecordedRun = !store && Array.isArray(listRows) && !listRow?.run;
  const unrecorded = noRecordedRun && html`<div class="header-html">
    ${listRow?.model ? html`<p>Model: ${listRow.model}</p>` : null}
    ${listRow?.effort ? html`<p>Effort: ${listRow.effort}</p>` : null}
    <p class="information-empty">No recorded run.</p>
  </div>`;
  // Until the first answer, an empty card says it is loading, or that the read failed.
  const unread = store ? !store.confirmed : pending;
  const [followingLatest, latest] = usePressed(followLatest);
  const runDetails = () => html`
    ${store && store.meta.details_html ? html`<${ServerHtml} html=${store.meta.details_html} class="details-html" id="details" />`
      : !wide && noRecordedRun ? unrecorded
      : unread && !stale ? html`<${Loading} label="Loading run details…" />`
      : html`<p class="empty">${unread ? 'Could not load the run details.' : 'No details yet.'}</p>`}
    <div class="details-nav">
      ${store && store.lineageRequest('previous') ? html`<button type="button" class="button" id="details-previous" onClick=${() => openLineage('previous')}>Previous run</button>` : null}
      ${store && store.lineageRequest('origin') ? html`<button type="button" class="button" id="details-origin" onClick=${() => openLineage('origin')}>Original run</button>` : null}
      ${store?.confirmed ? html`<button type="button" class="button" id="details-latest" aria-busy=${followingLatest ? 'true' : null}
        onClick=${latest}>Latest</button>` : null}
    </div>`;
  const infoTab = () => html`<div class="inspector-info">
    ${usageShown ? html`<section class="inspector-card inspector-usage" aria-labelledby="inspector-usage-heading">
      <h2 class="inspector-heading" id="inspector-usage-heading">Usage</h2>
      ${usageColumn()}
    </section>` : null}
    ${headerHtml || noRecordedRun || connecting ? html`<section class="inspector-card inspector-agent" aria-labelledby="inspector-agent-heading">
      <h2 class="inspector-heading" id="inspector-agent-heading">Agent information</h2>
      ${headerHtml ? headerMarkup() : noRecordedRun ? unrecorded
        : html`<${Loading} label="Loading agent information…" />`}
    </section>` : null}
    <section class="inspector-card inspector-run" aria-labelledby="inspector-run-heading">
      <h2 class="inspector-heading" id="inspector-run-heading">Run details</h2>
      ${runDetails()}
    </section>
    ${pluginCards()}
  </div>`;
  // User-initiated opens select the tab and move focus into the inspector.
  function openInspectorTab(id, focus = true) {
    if (!inspector) return;
    // A tab replaces an idle task (this view's or Start) and waits for a busy one.
    if (inspector.mode === 'column') {
      if (tasksBusy || !inspector.claim()) return;
      if (inspector.suspended) keepAfterStart.current = true;
      if (columnTask) {
        keepInspectorTab.current = true;
        setSheet(null);
      }
    }
    if (!inspector.open && beforeResize.current) beforeResize.current();
    setInspectorTab(id);
    inspector.setOpen(true, { focus });
  }
  function openReader(type, item) {
    if (!inspector) {
      setSheet({ type, item, holder: readerHolder(type, item) });
      return;
    }
    // Reopening the item on show keeps its loaded pages; a failed first read is retried.
    setInspectorReader((current) => readsItem(current, item) && !current.failed ? current : readerHolder(type, item));
    openInspectorTab('reader');
  }
  function clearReader() {
    setInspectorReader(null);
    // The focused Clear button leaves with the content; focus the Reader tab.
    inspector?.setOpen(true, { focus: true });
  }
  const phoneReader = reader?.type === 'tools' || reader?.type === 'event';
  const tabsShown = !!inspector?.open && !columnTask && !inspector.suspended;
  const keysShown = tabsShown && inspectorTab === 'keys';
  const promptsShown = tabsShown && inspectorTab === 'prompts';
  const unavailableReason = connecting ? CONNECTING_REASON : 'Actions are disabled while the agent is unavailable.';
  const promptable = actions && live?.can_prompt === true;
  const inspectorPrompts = inspector ? {
    shown: promptsShown,
    blocked: tabsBlocked,
    toggle: (shown) => {
      if (!shown) openInspectorTab('prompts', 'prompts-filter');
      else {
        if (tasksBusy) return;
        if (inspector.mode === 'column' && beforeResize.current) beforeResize.current();
        inspector.setOpen(false);
      }
    },
  } : null;
  function pickPrompt(text) {
    replaceDraft(env, currentRef, text);
    claim?.();
    document.getElementById('composer-input')?.focus();
  }
  const sheetNote = (text) => html`<p class="empty inspector-note">${text}</p>`;
  const readerTab = () => phoneReader ? sheetNote('This item is open in the reader sheet.')
    : !inspectorReader ? sheetNote(`Choose “${tier === 'desktop' ? 'Open in Reader' : 'Read the full message'}” or a ⚙ tools group in the timeline to read it here, beside the conversation.`)
    : html`<section class="inspector-reader" aria-labelledby="inspector-reader-heading">
      <div class="inspector-reader-head">
        <h2 class="inspector-heading" id="inspector-reader-heading">${readerTitle(inspectorReader)}</h2>
        <button type="button" class="button" id="reader-clear" onClick=${clearReader}>Clear</button>
      </div>
      <${Reader} env=${env} holder=${inspectorReader} tz=${tz} />
    </section>`;
  const keysTab = () => sheet?.type === 'keys' ? sheetNote('Send keys is open in a sheet.')
    : html`<${KeysPad} env=${env} target=${currentRef} state=${keysPad} setState=${setKeysPad} lock=${keysLock}
      onTargetGone=${onTargetGone} modes=${true} disabled=${!actions} reason=${actions ? null : unavailableReason} />`;
  const promptsTab = () => promptsSheet ? sheetNote('Past prompts are open in a sheet.')
    : promptable ? html`<${PromptsPicker} env=${env} target=${currentRef} onPick=${pickPrompt} />`
    : connecting ? html`<${Loading} label="Loading past prompts…" />`
    : html`<p class="composer-reason" id="prompts-unavailable">${!actions ? unavailableReason
      : (typeof live?.prompt_unavailable === 'string' && live.prompt_unavailable) || 'Prompting is unavailable for this agent.'}</p>`;
  const views = inspector ? inspectorViews(cardGroups, currentRef, store?.run, store?.inspectorVersions()) : [];
  useLayoutEffect(() => {
    if (!inspector) return;
    const plugin = inspectorTab.startsWith('plugin-');
    const missing = plugin && !cardsPending && peerStatus !== 'verifying' && !views.some(view => view.id === inspectorTab);
    inspector.pluginTab.current = plugin && !missing ? inspectorTab : null;
    if (missing) setInspectorTab('info');
  });
  const inspectorTabs = [
    { id: 'info', label: 'Info', render: infoTab },
    { id: 'reader', label: 'Reader', render: readerTab, indicator: !!inspectorReader },
    { id: 'keys', label: 'Keys', render: keysTab },
    { id: 'prompts', label: 'Prompts', render: promptsTab },
    ...views.map(view => ({
      id: view.id, label: view.label, key: view.key,
      render: () => html`<${InspectorSection} key=${view.key} env=${env} view=${view} />`,
    })),
  ];
  function toggleInspector() {
    if (tasksBusy) return;
    if (beforeResize.current) beforeResize.current();
    // Hiding the column ends an idle task in it.
    if (inspector.open && columnTask) setSheet(null);
    inspector.setOpen(!inspector.open, { focus: true });
  }
  function selectSplit() {
    if (splitReason) {
      env.toast(splitReason);
      return;
    }
    // The Timeline narrows to its pane: capture its position before the reflow.
    if (beforeResize.current) beforeResize.current();
    setTab('split');
  }
  function respondInTerminal() {
    const terminal = centerTab === 'split' ? centerPanel.current?.querySelector('.xterm-helper-textarea') : null;
    if (terminal) terminal.focus();
    else {
      setTab('term');
      // A focus would open the on-screen keyboard over a phone's terminal.
      terminalFocus.current = tier === 'desktop';
    }
  }
  // The web answer controls are in Timeline, so Term points to them.
  const answerFocus = useRef(false);
  const answerable = centerTab === 'term' && !!group && questionDraft?.phase !== 'submitted';
  const answerText = !answerable ? null : !live.pending_permission ? 'The agent has a question for you.'
    : group.permission.kind === 'plan' ? 'Claude’s plan is ready for review.'
    : `${askerName(live) ?? 'The agent'} asks to use ${escapeBidiControls(group.permission.name)}.`;
  const showNext = handled && others?.count > 0;
  const barHadFocus = !!document.activeElement?.closest?.('.answer-bar');
  useLayoutEffect(() => {
    if (barHadFocus && document.activeElement === document.body) {
      document.getElementById(`tab-${centerTab}`)?.focus({ preventScroll: true });
    }
  }, [answerable, showNext]);
  function answerInTimeline() {
    answerFocus.current = true;
    setTab('timeline');
  }
  const rejectionOf = (task) => taskRejection?.task === task ? taskRejection : null;
  const nameTask = (task) => {
    if (task.type === 'move') return 'Move agent';
    if (task.type === 'close') return 'Close agent?';
    const rejected = rejectionOf(task)?.submission;
    const own = !rejected || (rejected.operation === task.type && sameTarget(rejected.body.agent, task.agent));
    if (savedLaunch(env.session) || !own) return 'Start agent';
    return task.type === 'fork' ? 'Fork agent' : 'Dupe agent';
  };
  // A launch is saved before its reply. The title does not call it another task meanwhile.
  const namedTask = useRef({ task: null, title: '' });
  const taskTitle = (task) => {
    if (!taskLock.busy || namedTask.current.task !== task) namedTask.current = { task, title: nameTask(task) };
    return namedTask.current.title;
  };
  const manageSheet = (host) => {
    const task = host === 'panel' ? columnTask : taskValid && !column ? manageTask : null;
    if (!task) return null;
    const close = host === 'panel' ? exitTask : () => setSheet(null);
    if (task.type === 'move') return html`<${MoveSheet} env=${env} live=${live} agent=${task.agent} host=${host} lock=${taskLock}
      onClose=${close} onMove=${onMove} fallbackFocusRef=${sheetFallback} />`;
    if (task.type === 'close') return html`<${CloseSheet} env=${env} live=${live} agent=${task.agent} host=${host} lock=${taskLock}
      onClose=${close} onCloseSubmit=${onCloseSubmit} fallbackFocusRef=${sheetFallback} />`;
    return html`<${StartSheet} env=${env} operation=${task.type} agent=${task.agent} host=${host} lock=${taskLock}
      onClose=${close} fallbackFocusRef=${sheetFallback}
      current=${() => {
        const now = launchContext.current;
        return now.scope === task.scope && now.manage && sameTarget(task.agent, now.currentRef);
      }}
      rejection=${rejectionOf(task)}
      onRejection=${(value) => {
        const now = launchContext.current;
        const open = mounted.current && sheetRef.current === task && now.scope === task.scope && now.manage && sameTarget(task.agent, now.currentRef);
        if (open) setTaskRejection(value && { task, ...value });
        return open;
      }}
      takeSubmit=${() => {
        const armed = !!task.submitOnce?.armed;
        if (armed) task.submitOnce.armed = false;
        return armed;
      }}
      onEditStart=${(body) => { setSheet(null); onEditStart(body); }} editDisabled=${tasksBusy}
      onLaunched=${(launch) => { setPendingLaunch({ launch, entry: launchContext.current.entry }); setSheet(null); refreshAgents(); }} />`;
  };
  const inspectorTask = columnTask ? {
    id: columnTask.type === 'move' ? 'task-move' : columnTask.type === 'close' ? 'task-close-agent' : 'task-start',
    title: taskTitle(columnTask), back: true, busy: taskLock.busy, onExit: exitTask,
    fallbackFocus: () => sheetFallback.current, render: () => manageSheet('panel'),
  } : null;
  const centerTabs = tier === 'desktop' ? ['timeline', 'term', 'split'] : tier === 'split' ? ['timeline', 'term'] : ['timeline', 'term', 'details'];
  const timelineShown = centerTab === 'timeline' || centerTab === 'split';
  const waitingForDisplay = route.bind && !!store && awaitingCardRead(tail);
  const confirmedDisplay = !waitingForDisplay && tail?.status === 'ok';
  const displayReady = !peerStatus && !!timelineLive && confirmedDisplay;
  const display = useMemo(() => displayReady ? store.pluginItems(env.config.sections) : null,
    [store, version, displayReady, env.config.sections]);
  const actionItems = useMemo(() => display ? [...display.notes.values()].flat()
    : peerRejected || confirmedDisplay ? [] : null, [display, peerRejected, confirmedDisplay]);
  const termShown = centerTab === 'term' || centerTab === 'split';
  return html`<main class=${cx('page', 'detail-page', termShown && 'detail-term')}
    onClick=${openFile}
    aria-label="Agent detail" tabindex="-1" ref=${pane}>
    <header class="app-header detail-header" id="detail-header">
      <div class="header-row detail-summary">
        ${(showBack || sectionReturn) && html`<button type="button" class="icon-button" id="detail-back"
          aria-label=${sectionReturn ? `Back to ${sectionReturn.label}` : 'Back'} title=${sectionReturn ? `Back to ${sectionReturn.label}` : null} onClick=${back}>‹</button>`}
        <div class="header-main">
          <h1 class="header-title" title=${fullTitle} aria-describedby=${context.length ? 'run-context' : null}>${title}</h1>
          ${shown ? html`<${StateBadge} row=${shown} />` : null}
          ${context.length ? html`<div class="run-context" id="run-context">
            ${context.map(([label, value]) => html`<span key=${label} class=${`run-${label.toLowerCase()}`} title=${`${label}: ${value}`}>
              <span class="visually-hidden">${label}: </span>${value}
            </span>`)}
          </div>` : null}
        </div>
        ${inspector ? html`<${InspectorToggle} open=${inspector.open} disabled=${tasksBusy} onToggle=${toggleInspector} />
          ${columnOpen ? html`<${InspectorSkip} />` : null}`
        : html`<button type="button" class="icon-button" id="detail-information-toggle"
          aria-label=${`${informationOpen ? 'Hide' : 'Show'} agent information`} aria-expanded=${String(informationOpen)} aria-controls="detail-information"
          onClick=${() => { if (beforeResize.current) beforeResize.current(); setInformationOpen((open) => !open); }}>
          <span aria-hidden="true">ⓘ</span>
        </button>`}
        ${actions && currentRef && !wide ? html`<button type="button" class="icon-button" id="overflow-button" aria-label="More actions" aria-haspopup="dialog"
          ref=${overflowButton} onClick=${() => setSheet({ type: 'overflow' })}>⋯</button>` : null}
      </div>
      ${toolbarKey !== null ? html`<${ActionToolbar} key=${toolbarKey} env=${env} live=${live} target=${currentRef} manage=${manage}
        interrupt=${interrupt} escPending=${!!escTarget && sameTarget(escTarget, currentRef)} onTargetGone=${onTargetGone} openTask=${openTask}
        tasks=${{ column, active: columnTask?.type ?? null, busy: tasksBusy }}
        stopRef=${toolbarStop} hadFocusRef=${toolbarHadFocus}
        launch=${inlineLaunch && sameTarget(inlineLaunch.agent, currentRef) ? inlineLaunch : null} startLaunch=${startInlineLaunch}
        dismissLaunchError=${dismissLaunchError} onKeys=${() => openInspectorTab('keys')} keysShown=${keysShown} />`
        : wide && connecting ? html`<${ToolbarPlaceholder} row=${shown} peer=${scoped} />` : null}
      ${inspector ? null : html`<section id="detail-information" class="detail-information" aria-label="Agent information" tabindex="0" hidden=${!informationOpen}>
        <div class="information-body">
          ${headerHtml ? headerMarkup() : unrecorded}
          ${usageColumn()}
        </div>
      </section>`}
      <div class=${cx('segmented', connecting && 'segmented-connecting')} role="tablist" aria-label="Agent views">
        ${centerTabs.map((t) => html`<button type="button" role="tab" id=${`tab-${t}`} aria-controls=${`panel-${t}`}
          aria-selected=${centerTab === t ? 'true' : 'false'} class=${cx('segment', centerTab === t && 'segment-active')}
          disabled=${t === 'term' && !actions}
          aria-disabled=${t === 'split' && splitReason ? 'true' : null} title=${t === 'split' ? splitReason : null}
          aria-describedby=${t === 'split' && splitReason ? 'split-unavailable' : null}
          onClick=${t === 'split' ? selectSplit : () => setTab(t)}>${t[0].toUpperCase()}${t.slice(1)}</button>`)}
      </div>
      <${TimelineLinks} links=${waitingForDisplay ? null : timelineShown && display ? display.links : NO_ITEMS}
        origin=${cardOrigin} remember=${env.rememberCard} inspectorOpen=${!!inspector?.open} pane=${pane}
        detail=${{ target: currentRef, run: store?.run, tab: centerTab }} memory=${memory} />
      ${splitReason ? html`<span class="visually-hidden" id="split-unavailable">${splitReason}</span>` : null}
    </header>
    <div class="banners">
      ${pendingLaunch && pendingLaunch.entry === entry ? html`<${LaunchWait} key=${pendingLaunch.launch.body.submission_id} env=${env} launched=${pendingLaunch.launch} data=${list?.data}
      setWaiting=${setWaitingForLaunch} onDone=${() => setPendingLaunch(null)} />` : null}
      ${!route.bind ? html`<${Banner} id="banner-stored" tone="info">Viewing a stored run, not the live agent.<//>` : null}
      ${route.bind && meta.agent_gone ? html`<${Banner} id="banner-agent-gone" tone="warn">${store
        ? 'This agent is gone. Its history stays readable and actions are disabled. Checking for its return…'
        : 'This agent is unavailable. Return to Agents and reopen its card.'}<//>` : null}
      ${peerRejected && !meta.agent_gone ? html`<${Banner} tone="warn">
        The peer could not be verified. Refresh Agents and reopen its card before trying again.<//>` : null}
      ${retargetNotice ? html`<${Banner} id="banner-retargeted" tone="info"
        actions=${html`<button type="button" class="link-button" onClick=${() => setRetargetNotice(false)}>Dismiss</button>`}>
        The agent moved to a new run; the timeline was reset.<//>` : null}
      ${stale ? html`<${Banner} id="banner-offline" tone="warn"
        actions=${html`<button type="button" class="link-button" aria-busy=${retrying ? 'true' : null} onClick=${retry}>Retry</button>`}>${freshnessText(lookup, now, !!store?.loaded)}<//>` : null}
      ${usesList && !listRow && !(wide && connecting) ? html`<${Banner} id="banner-no-run" tone="info">${listRows ? 'This agent is not running.' : 'Looking for this agent…'}<//>` : null}
    </div>
    ${answerable ? html`<div class="answer-bar" id="answer-bar">
      <span class="answer-bar-text" role="status">${answerText}</span>
      <button type="button" class="button" id="answer-in-timeline" onClick=${answerInTimeline}>Answer in Timeline</button>
    </div>` : null}
    <div class="detail-body-wrap">
      <div class=${cx('detail-body', stale && 'is-stale')}>
        <div id=${`panel-${centerTab}`} role="tabpanel" aria-labelledby=${`tab-${centerTab}`}
          class=${cx('panel', centerTab === 'split' && 'panel-split')} ref=${centerPanel}>
          <${PluginActionScope} items=${actionItems}>
          ${timelineShown ? html`<${Timeline} api=${env.api} notes=${display?.notes} items=${undecided ? NO_ITEMS : items} stale=${stale} live=${timelineLive} draft=${questionDraft?.key === questionKey ? questionDraft : null} changeDraft=${setQuestionDraft} submit=${submitQuestion} memory=${memory} loaded=${!undecided && (store ? store.loaded || store.confirmed : !pending)} failed=${stale} waitingForAgent=${waitingForAgent} layoutKey=${`${informationOpen}:${columnOpen}:${centerTab === 'split'}`} beforeResize=${beforeResize}
            confirmed=${store?.confirmed && !waitingForDisplay} agentGone=${store?.loaded && meta.agent_gone}
            cardRevision=${cardRevision} earlier=${!undecided && store && !!store.earlierRequest()} loadingEarlier=${loadingEarlier} onEarlier=${loadEarlier}
            onRespondInTerminal=${needsTerminal ? respondInTerminal : null}
            onTools=${(item) => openReader('tools', item)} onEvent=${(item) => openReader('event', item)} full=${tier === 'desktop' ? fullMessages : null}
            activeReader=${inspector ? inspectorReader : null} readerBlocked=${tabsBlocked}
            answerFocus=${answerFocus} outgoing=${outgoing} />` : null}
          <//>
          ${termShown ? (actions ? html`<${TermPanel} key=${JSON.stringify(currentRef)} env=${env}
            target=${currentRef} resumed=${!!document.activeElement?.matches('.xterm-helper-textarea')} onTargetGone=${onTargetGone} desktop=${tier === 'desktop'} wide=${tier !== 'phone'} onAllKeys=${inspector ? () => openInspectorTab('keys') : null}
            allKeysShown=${keysShown} allKeysBlocked=${tabsBlocked} />`
            : stale ? html`<p class="empty" id="term-pending">Could not load this agent.</p>`
              : html`<${Loading} class="loading-area" id="term-pending" label="Looking for the live agent…" />`) : null}
          ${centerTab === 'details' ? html`<div class="details-panel">${runDetails()}${pluginCards()}</div>` : null}
        </div>
      </div>
    </div>
    ${showNext ? html`<div class="answer-bar next-bar" id="next-bar">
      <span class="answer-bar-text" role="status">${others.count === 1 ? '1 more agent needs you.' : `${others.count} more agents need you.`}</span>
      <button type="button" class="button" id="detail-next-waiting" aria-label="Next waiting agent" onClick=${others.open}>Next ›</button>
    </div>` : null}
    ${route.bind && live && !(scoped && unavailable) ? html`<footer class="composer-dock">
      ${!scoped ? html`<${StaleSubmissions} env=${env} agentId=${route.id} current=${currentRef} canPrompt=${actions && !!live.can_prompt} />` : null}
      <${Composer} env=${env} live=${live} target=${currentRef} enabled=${actions}
        onTargetChanged=${(state) => state === 'incompatible' ? onTargetGone() : refreshTarget()}
        onEdit=${() => { editedAt.current = performance.now(); claim?.(); }} onSend=${() => { claim?.(); toLatest(); }} seen=${seen} showsQueued=${centerTab === 'timeline' || centerTab === 'split'} desktop=${tier === 'desktop'} inspectorPrompts=${inspectorPrompts} onPromptsSheet=${setPromptsSheet} />
    </footer>` : wide && connecting ? html`<${ComposerPlaceholder} env=${env} row=${shown} desktop=${tier === 'desktop'} />` : null}
    ${((route.bind && !scoped && !live && !connecting) || scopedRecovery) ? html`<${StaleSubmissions} env=${env}
      agentId=${route.id} scoped=${recoverScoped} dock=${true} />` : null}
    ${actions && sheet?.type === 'overflow' ? html`<${OverflowSheet} env=${env} live=${live} target=${currentRef} onClose=${() => setSheet(null)}
      fallbackFocusRef=${sheetFallback}
      onManage=${manage ? (type) => openTask({ type, agent: currentRef,
        // This press is the only one that submits without another: a Dupe has no
        // fields. A saved launch is recovered first, and that needs its own press.
        ...(type === 'dupe' && !savedLaunch(env.session) ? { submitOnce: { armed: true } } : {}) }) : null}
      onInterrupt=${() => setSheet({ type: 'interrupt' })} onKeys=${() => setSheet({ type: 'keys' })} onTargetGone=${onTargetGone} />` : null}
    ${manageSheet('sheet')}
    ${actions && sheet?.type === 'interrupt' ? html`<${ConfirmSheet} id="sheet-interrupt-confirm" title="Interrupt the agent?" danger=${true}
      message="This sends a single Esc key to the agent's terminal. It is not retried automatically."
      confirmLabel="Send Esc" confirmId="action-interrupt-confirm" onClose=${() => setSheet(null)} onConfirm=${interrupt}
      fallbackFocusRef=${sheetFallback} />` : null}
    ${actions && sheet?.type === 'keys' ? html`<${KeysSheet} env=${env} target=${currentRef} state=${keysPad} setState=${setKeysPad}
      lock=${keysLock} onClose=${() => setSheet(null)} onTargetGone=${onTargetGone}
      fallbackFocusRef=${sheetFallback} opener=${sheet.handoff ? sheetFallback.current : undefined} />` : null}
    ${phoneReader ? html`<${ReaderSheet} key=${reader.holder.id} env=${env} holder=${reader.holder} tz=${tz}
      onClose=${() => setSheet(null)} inactive=${!!preview}
      opener=${reader.handoff ? sheetFallback.current : undefined} fallbackFocusRef=${reader.handoff ? sheetFallback : undefined} />` : null}
    ${preview ? html`<${FilePreviewSheet} env=${env}
      key=${JSON.stringify([preview.run, preview.path, preview.line])} run=${preview.run} path=${preview.path} line=${preview.line}
      opener=${preview.opener} fallbackFocusRef=${pane} onClose=${() => setSheet(preview.returnTo)} />` : null}
  </main>${inspector && !inspector.suspended ? html`<${Inspector} storage=${env.local} mode=${inspector.mode} open=${inspector.open} focusRequest=${inspector.focus}
    consumeFocus=${inspector.consumeFocus} setOpen=${inspector.setOpen} tabs=${inspectorTabs}
    selected=${inspectorTab} onSelect=${setInspectorTab} onClick=${openFile} task=${inspectorTask} />` : null}`;
}
