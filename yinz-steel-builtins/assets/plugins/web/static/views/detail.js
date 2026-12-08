// Agent detail (#/a/<id>?run=…&tab=…): Timeline | Term | Details, composer and sheets.
import {
  clientTimezone, describeError, freshnessText,
} from '../api.js';
import { ToolsReader } from '../timeline.js';
import { sameTarget, targetOf, validTarget } from '../submission.js';
import { controlTarget, detailHash, detailListRow, isPeerDetail, isScopedPeer, sectionHash, validGroupId } from '../app-route.js';
import {
  html, useState, useEffect, useLayoutEffect, useMemo, useRef, useCallback, usePoller, useNow,
  ServerHtml, StateBadge, UsageColumn, Banner, paneTitle, responseText, cx,
} from './ui.js';
import { StartSheet, LaunchWait, MoveSheet, CloseSheet } from './manage.js';
import { Sheet, ConfirmSheet } from './sheets.js';
import { Composer, StaleSubmissions } from './composer.js';
import { TermPanel } from './term.js';
import { KeysSheet } from './keys.js';

const KIND_LABELS = { prompt: 'You', message: 'Agent', result: 'Result', plan: 'Plan', question: 'Question', step: 'Step', summary: 'Summary', tool_call: 'Tool call', tool_result: 'Tool result', tools: 'Tools' };
const PEER_HANDOFF_MS = 10000;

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

function pendingPrompt(live) {
  return live?.pending_permission || live?.pending_question;
}

function promptIdentity(live) {
  const prompt = pendingPrompt(live);
  return live?.ref && prompt ? JSON.stringify([live.ref.id, live.ref.kind, live.ref.session_id,
    live.run, prompt.token]) : null;
}

function QuestionForm({ group, draft, changeDraft, submit, stale }) {
  const { answers, phase } = draft;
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
  if (done) return html`<p role="status">Answer submitted.</p>`;
  return html`<form class="question-form timeline-item" onSubmit=${send}>
    ${group.questions.map((q, i) => {
      const answer = answers[i];
      const type = q.multiple ? 'checkbox' : 'radio';
      return html`<fieldset disabled=${busy || stale} key=${q.id}>
        <legend>${q.header && q.header !== q.question ? html`<small>${q.header}</small>` : null}${q.question}</legend>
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
    ${stale ? html`<p role="status">Checking whether this question is still open…</p>` : null}
    <button class="button button-primary" type="submit" disabled=${busy || stale || answers.some(a => !a.choices.length && !a.text?.trim())}>
      ${busy ? 'Submitting…' : 'Submit answers'}</button>
  </form>`;
}

function escapeBidiControls(text) {
  return (text ?? '').replace(/\p{Bidi_Control}/gu, ch => '\\u' + ch.codePointAt(0).toString(16).toUpperCase().padStart(4, '0'));
}

function PermissionCard({ permission, draft, submit, stale }) {
  const plan = permission.kind === 'plan';
  const busy = draft.phase === 'sending';
  stale ||= draft.phase === 'checking';
  if (draft.phase === 'submitted') return html`<p role="status">Decision submitted.</p>`;
  return html`<section class="permission-card timeline-item" aria-labelledby="permission-heading">
    <h3 id="permission-heading">${plan ? 'Review Claude’s plan' : `Allow Claude to use ${escapeBidiControls(permission.name)}?`}</h3>
    <pre>${escapeBidiControls(plan ? permission.plan : permission.input_preview)}</pre>
    ${stale || busy ? html`<p role="status">${busy ? 'Submitting…' : 'Checking whether this request is still open…'}</p>` : null}
    <div class="permission-actions">
      <button type="button" class="button" disabled=${busy || stale}
        onClick=${() => submit(draft, 'deny')}>${plan ? 'Keep planning' : 'Deny'}</button>
      <button type="button" class="button button-primary" disabled=${busy || stale}
        onClick=${() => submit(draft, 'allow')}>${plan ? 'Approve plan in Manual mode' : 'Allow once'}</button>
    </div>
  </section>`;
}

function TimelineItem({ item, onTools, onEvent }) {
  if (item.kind === 'tools') {
    const n = Number.isInteger(item.tool_calls) ? item.tool_calls : 0;
    return html`<div class="timeline-item tools-item" data-key=${item.key}>
      <button type="button" class="tools-group" onClick=${() => onTools(item)} disabled=${!item.request}
        aria-label=${`Show ${n} tool calls${item.time ? ` from ${item.time}` : ''}`}>
        <span class="tools-glyph" aria-hidden="true">⚙</span> tools ×${n}
        ${item.time ? html`<span class="event-time">${item.time}</span>` : null}
      </button>
    </div>`;
  }
  return html`<article class=${cx('timeline-item', 'event', `kind-${/^[a-z_]{1,32}$/.test(item.kind || '') ? item.kind : 'other'}`)} data-key=${item.key}>
    <div class="event-meta"><span class="event-kind">${kindLabel(item.kind)}</span>${item.time ? html` <span class="event-time">${item.time}</span>` : null}</div>
    <${ServerHtml} html=${item.html} class="event-body" />
    ${item.truncated ? html`<button type="button" class="link-button event-read" onClick=${() => onEvent(item)}>Read the full message</button>` : null}
  </article>`;
}

/**
 * Newest at the bottom. Stays pinned only when already at the bottom; otherwise
 * the first visible item is kept in place (prepends, group splits, reader close)
 * and a "New messages" control appears.
 */
function Timeline({ items, live, draft, changeDraft, submit, stale, memory, earlier, loadingEarlier, onEarlier, onTools, onEvent, onRespondInTerminal, loaded, waitingForAgent, layoutKey, beforeResize }) {
  const group = live?.pending_question;
  const permission = live?.pending_permission;
  const ref = useRef(null);
  const [fresh, setFresh] = useState(false);
  const lastKey = useRef(memory.lastKey);
  const capture = useCallback((el) => {
    memory.atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 32;
    if (memory.atBottom) setFresh(false);
    const top = el.scrollTop;
    memory.anchor = null;
    for (const node of el.querySelectorAll('[data-key]')) {
      if (node.offsetTop + node.offsetHeight > top) {
        memory.anchor = { key: node.getAttribute('data-key'), offset: node.offsetTop - top };
        break;
      }
    }
  }, [memory]);
  const restore = useCallback((el) => {
    // Write only when the position must change: assigning scrollTop during a touch
    // drag or fling can stop momentum scrolling.
    if (memory.atBottom) {
      if (el.scrollHeight - el.scrollTop - el.clientHeight > 1) el.scrollTop = el.scrollHeight;
    } else if (memory.anchor) {
      const node = [...el.querySelectorAll('[data-key]')].find((n) => n.getAttribute('data-key') === memory.anchor.key);
      const target = node ? Math.max(0, Math.min(el.scrollHeight - el.clientHeight, node.offsetTop - memory.anchor.offset)) : null;
      if (target !== null && Math.abs(el.scrollTop - target) > 1) el.scrollTop = target;
    }
  }, [memory]);
  useLayoutEffect(() => {
    const last = items.length ? items[items.length - 1].key : null;
    if (!memory.atBottom && lastKey.current !== null && last !== lastKey.current) setFresh(true);
    lastKey.current = last;
    memory.lastKey = last;
  }, [items]);
  const measure = useScrollLayout(ref, capture, restore, items, `${layoutKey}|${waitingForAgent}|${!!onRespondInTerminal}|${pendingPrompt(live)?.token || ''}`, beforeResize);
  // Replace the matching tail preview while the provider request owns the form.
  const preview = group?.questions.map(q => [q.header !== q.question && q.header, q.question,
    ...q.options.map(option => '- ' + option.label)].filter(Boolean).join('\n')).join('\n\n');
  const tail = items.at(-1);
  const form = group && draft ? html`<${QuestionForm} key=${draft.key} group=${group} draft=${draft}
    changeDraft=${changeDraft} submit=${submit} stale=${stale || live.question_unavailable} />` : null;
  const toBottom = () => {
    const el = ref.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    memory.atBottom = true;
    setFresh(false);
  };
  return html`<div class="timeline-wrap">
    <div class="timeline-scroll" ref=${ref} onScroll=${measure} id="timeline" aria-live="off">
      ${earlier ? html`<div class="timeline-earlier"><button type="button" class="button" id="timeline-earlier" disabled=${loadingEarlier}
        onClick=${onEarlier}>${loadingEarlier ? 'Loading…' : 'Load earlier'}</button></div>` : null}
      ${loaded && !items.length && !group && !permission ? html`<p class="empty">No messages in this run yet.</p>` : null}
      ${!loaded ? html`<p class="empty">Loading timeline…</p>` : null}
      ${items.map((item) => form && item === tail && item.kind === 'question' && item.markdown === preview ? null : html`<${TimelineItem} key=${item.key} item=${item} onTools=${onTools} onEvent=${onEvent} />`)}
      ${form}
      ${permission && draft ? html`<${PermissionCard} key=${draft.key} permission=${permission.permission}
        draft=${draft} submit=${submit} stale=${stale || live.question_unavailable} />` : null}
      ${onRespondInTerminal ? html`<div class="timeline-response">
        <button type="button" class="button" onClick=${onRespondInTerminal}>Respond in terminal</button>
      </div>` : null}
      <div class="timeline-response" role="status" aria-live="polite">${waitingForAgent ? html`
        <span class="timeline-spinner" aria-hidden="true"></span>Waiting for agent…
      ` : null}</div>
    </div>
    ${fresh ? html`<button type="button" class="new-messages" id="timeline-new" onClick=${toBottom}>↓ New messages</button>` : null}
  </div>`;
}

function ReaderBody({ reader, error, loading }) {
  if (error) return html`<p class="error-text" role="alert">${error}</p>`;
  if (loading && !reader) return html`<p class="empty">Loading…</p>`;
  if (!reader) return null;
  return html`<div class="reader">
    ${reader.header ? html`<p class="reader-header">${String(reader.header)}</p>` : null}
    <${ServerHtml} html=${reader.html} class="reader-body" />
  </div>`;
}

function EventReaderSheet({ env, item, tz, onClose, inactive }) {
  const [state, setState] = useState({ loading: true, reader: null, error: null });
  useEffect(() => {
    const controller = new AbortController();
    env.api.read(item.request, tz, { signal: controller.signal }).then((r) => {
      if (controller.signal.aborted) return;
      setState(r.ok ? { loading: false, reader: r.data, error: null } : { loading: false, reader: null, error: describeError(r) });
    });
    return () => controller.abort();
  }, []);
  return html`<${Sheet} id="sheet-reader" title=${`${kindLabel(item.kind)}${item.time ? ` · ${item.time}` : ''}`}
    onClose=${onClose} wide=${true} inactive=${inactive}>
    <${ReaderBody} ...${state} />
  <//>`;
}

function FilePreviewSheet({ env, run, path, onClose, opener, fallbackFocusRef }) {
  const [result, setResult] = useState(null);
  useEffect(() => {
    const controller = new AbortController();
    env.api.post('/api/file', { run, path }, { signal: controller.signal }).then((response) => {
      if (!controller.signal.aborted) setResult(response);
    });
    return () => controller.abort();
  }, [run, path]);
  const text = result?.data?.text;
  return html`<${Sheet} id="sheet-file" title=${escapeBidiControls(path)} onClose=${onClose} wide=${true}
    opener=${opener} fallbackFocusRef=${fallbackFocusRef}>
    ${!result ? html`<p class="empty" role="status">Loading file…</p>`
      : typeof text !== 'string' ? html`<p class="error-text" role="alert">${describeError(result.ok ? { kind: 'malformed' } : result)}</p>`
      : text === '' ? html`<p class="empty">This file is empty.</p>`
      : html`<pre class="file-preview" tabindex="0">${text}</pre>`}
    ${result?.data?.truncated ? html`<p class="hint">Showing the first 256 KiB.</p>` : null}
  <//>`;
}

function ToolsReaderSheet({ env, item, tz, onClose, inactive }) {
  const reader = useMemo(() => new ToolsReader(item.request), []);
  const [, setVersion] = useState(0);
  const [state, setState] = useState({ loading: false, error: null });
  const controller = useRef(null);
  const load = useCallback(async (request) => {
    if (!request || controller.current) return;
    controller.current = new AbortController();
    setState({ loading: true, error: null });
    const ticket = reader.ticket();
    const r = await env.api.read(request, tz, { signal: controller.current.signal });
    const aborted = controller.current.signal.aborted;
    controller.current = null;
    if (aborted) return;
    if (r.ok) reader.apply(ticket, r.data);
    setState({ loading: false, error: r.ok ? null : describeError(r) });
    setVersion((v) => v + 1);
  }, [reader]);
  useEffect(() => {
    load(reader.firstRequest());
    return () => {
      reader.gen += 1;
      if (controller.current) controller.current.abort();
    };
  }, []);
  const next = reader.nextRequest();
  return html`<${Sheet} id="sheet-reader" title=${`Tools ×${item.tool_calls || 0}`}
    onClose=${onClose} wide=${true} inactive=${inactive}>
    ${next ? html`<button type="button" class="button" id="reader-more" disabled=${state.loading} onClick=${() => load(next)}>
      ${state.loading ? 'Loading…' : 'Load older records'}</button>` : null}
    ${reader.pages.map((page, i) => html`<${ReaderBody} key=${i} reader=${page} />`)}
    ${state.error ? html`<p class="error-text" role="alert">${state.error}</p>` : null}
    ${state.loading && !reader.pages.length ? html`<p class="empty">Loading…</p>` : null}
    ${reader.pages.length ? html`<p class="hint">Bounded previews of retained tool records, 30 per page.</p>` : null}
  <//>`;
}

function OverflowSheet({ env, live, target, onClose, onInterrupt, onKeys, onManage, onTargetGone }) {
  const peer = live.current_session === false;
  async function focus() {
    onClose();
    const r = await env.api.post('/api/agent/focus', { agent: target });
    if (r.code === 'target_changed') {
      env.toast('The agent changed or disappeared.');
      onTargetGone();
    } else if (r.ok && r.data?.ok === true) {
      env.toast(peer ? `Desktop switched to session ${live.session}.` : 'Focused on the desktop.');
    } else if (r.status !== 401) {
      env.toast(describeError(r.ok ? { kind: 'malformed' } : r));
    }
  }
  return html`<${Sheet} id="sheet-overflow" title="Actions" onClose=${onClose}>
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

function chooseTab(route, live) {
  if (route.tab) return route.tab;
  return live && live.state === 'waiting' ? 'term' : 'timeline';
}

export function DetailView({ env, route, implicit, showBack, sectionReturn, groupKey, reportRetarget, storedSource, peerStatus, rejectPeer, verifiedPeer, list, refreshAgents, agentsRequestId, setWaitingForLaunch }) {
  const peerRejected = peerStatus === 'rejected';
  const pane = useRef(null);
  useLayoutEffect(() => {
    // A Timeline opened from a section replaced the control that opened it.
    const fromSection = !implicit && route.navigation?.from === 'section' && !focusedNavigations.has(route.navigation);
    if (fromSection) focusedNavigations.add(route.navigation);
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
  const tab = route.tab || defaultTab;
  // A tail request can finish after the user has chosen another tab.
  const currentPage = useRef(null);
  currentPage.current = { tab, implicit };
  const [sheet, setSheet] = useState(null);
  const [pendingLaunch, setPendingLaunch] = useState(null);
  const entry = window.history.state?.yinzIndex;
  useLayoutEffect(() => {
    if (pendingLaunch && pendingLaunch.entry !== entry) setPendingLaunch(null);
    // A reader under a file preview has no entry and survives, as it does alone.
    if (sheet && Object.hasOwn(sheet, 'entry') && sheet.entry !== entry) setSheet(sheet.type === 'file' ? sheet.returnTo : null);
  }, [entry]);
  const [informationOpen, setInformationOpen] = useState(false);
  const beforeResize = useRef(null);
  const [retargetNotice, setRetargetNotice] = useState(false);
  const [loadingEarlier, setLoadingEarlier] = useState(false);
  const earlierController = useRef(null);
  const memory = useRef({ atBottom: true, anchor: null, lastKey: null }).current;
  const lastRef = useRef(null);
  const liveRow = useRef(null);
  const [sending, setSending] = useState(null);
  const [awaitingStatus, setAwaitingStatus] = useState(null);
  const [questionDraft, setQuestionDraft] = useState(null);
  const now = useNow(1000);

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

  const [tail, refreshTail] = usePoller({
    key: identity,
    enabled: !!store,
    intervalMs: env.config.poll.tail_ms,
    env,
    run: async ({ signal }) => {
      for (;;) {
        const confirmation = questionDraft?.phase === 'checking' ? questionDraft : null;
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
              bump();
              continue; // Read the recreated archive from its initial page now.
            }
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
  useEffect(() => {
    if (!implicit && listRow?.run) env.replaceHash(detailHash({ id: route.id, run: listRow.run, tab: tab || undefined }));
  }, [implicit, listRow?.run]);

  const meta = store ? store.meta : { live: listRow, agent_gone: Array.isArray(listRows) && !listRow };
  const live = route.bind ? meta.live : null;
  liveRow.current = live;
  const candidate = controlTarget(live);
  const currentRef = candidate?.id === route.id ? candidate : null;
  const actions = route.bind && !!currentRef && !meta.agent_gone && !peerRejected;
  const timelineLive = actions && live.run === store?.run ? live : null;
  const group = pendingPrompt(timelineLive);
  const needsTerminal = actions && currentRef.kind === 'claude' && live.state === 'waiting'
    && live.wait_needs_a_person && !group;
  const questionKey = group ? promptIdentity(live) : null;
  useLayoutEffect(() => {
    setQuestionDraft(questionKey ? {
      key: questionKey, token: group.token, phase: 'editing',
      answers: group.questions?.map(q => ({ id: q.id, choices: [], text: null })),
    } : null);
  }, [questionKey, visit]);
  useLayoutEffect(() => {
    if (peerStatus === 'verifying' && actions) verifiedPeer(route.id);
  }, [peerStatus, actions, route.id]);
  const manage = actions && !scoped && live.current_session === true;
  const unavailable = meta.agent_gone || peerRejected || ((store?.confirmed || listRows) && !currentRef);
  const lookup = store ? tail : usesList ? list : null;
  const stale = lookup && ['offline', 'retrying', 'error'].includes(lookup.status);
  const scopedRecovery = recoverScoped && (unavailable || (!currentRef && stale));
  const refreshTarget = store ? refreshTail : refreshAgents;

  function onTargetGone() {
    if (scoped) rejectPeer(route.id);
    refreshTarget();
  }

  useEffect(() => {
    if (!actions) {
      setSheet((value) => ['overflow', 'interrupt', 'keys'].includes(value?.type) ? null : value);
    }
  }, [actions]);
  const scope = useMemo(() => actions && currentRef ? { target: currentRef } : null,
    [actions, store?.run, currentRef?.id, currentRef?.kind, currentRef?.session_id]);

  useLayoutEffect(() => {
    setAwaitingStatus(null);
    setSending(scope && env.submissions.view(scope.target).state === 'sending' ? scope : null);
    if (!scope) return undefined;
    return env.submissions.subscribe((target, classification) => {
      if (!sameTarget(target, scope.target)) return;
      setSending(env.submissions.view(target).state === 'sending' ? scope : null);
      if (classification?.state === 'submitted') {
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

  function onRetarget(previousRef) {
    reportRetarget(store.run);
    setRetargetNotice(true);
    memory.atBottom = true;
    memory.anchor = null;
    if (!scoped && previousRef && validTarget(previousRef)) {
      env.submissions.markIncompatible(targetOf(previousRef), { reason: 'The agent moved to a new run. This prompt was not sent to it.' });
    }
    if (earlierController.current) earlierController.current.abort();
    setSheet((current) => current?.type === 'file' && !current.returnTo ? null : current);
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

  // Default tab once, when the agent state is first known (waiting -> Screen).
  const known = store ? store.confirmed : !!listRow;
  useEffect(() => {
    if (!tab && known) setDefaultTab(chooseTab(route, live));
  }, [known, tab]);
  const activeTab = tab || 'timeline';
  function openFile(event) {
    const opener = event.target.closest?.('a[data-file-path]');
    if (!opener) return;
    // File links have no navigable target: never let `href="#"` leave the chat.
    event.preventDefault();
    const path = opener.dataset.filePath;
    // Resolve the reader on screen, which stays under an open preview.
    const shown = sheet?.type === 'file' ? sheet.returnTo : sheet;
    const returnTo = opener.closest('#sheet-reader') ? shown : null;
    const run = returnTo ? returnTo.item?.request?.run : store?.run;
    if (!path || typeof run !== 'string' || !run) return;
    setSheet({ type: 'file', run, path, entry, returnTo, opener });
  }

  function setTab(next) {
    const navigate = implicit ? env.pushHash : env.replaceHash;
    navigate(detailHash({ id: route.id, run: store ? store.run : route.run, tab: next, bind: route.bind }));
  }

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
    if (visit.signal.aborted) return;
    if (earlierController.current === controller) earlierController.current = null;
    setLoadingEarlier(false);
    if (controller.signal.aborted || env.api.stale(r)) return;
    if (r.ok) {
      if (applyHistory(ticket, r.data).applied) bump();
    } else if (r.status !== 401) env.toast(`Could not load earlier messages: ${describeError(r)}`);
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
    } else if (!r.ok && r.status !== 401) env.toast(describeError(r));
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
    return ({ session, group }) => {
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
    const sending = { ...draft, phase: 'sending' };
    setQuestionDraft(sending);
    const { token, answers } = draft;
    const submission = decision ? { token, decision } : { token, answers };
    const result = await env.api.post('/api/agent/question/answer', { agent: currentRef, run: live.run, submission });
    if (visit.signal.aborted) return;
    const submitted = result.ok && result.data?.submitted;
    const next = submitted ? { ...draft, phase: 'submitted', answers: [] }
      : { ...draft, phase: result.code === 'invalid' ? 'editing' : 'checking' };
    setQuestionDraft(current => current === sending ? next : current);
    if (!submitted) env.toast(result.ok ? 'This prompt has closed.' : describeError(result));
    if (next.phase !== 'checking') refreshTail({ afterInflight: true });
  }

  useEffect(() => {
    if (questionDraft?.phase === 'checking') refreshTail({ afterInflight: true });
  }, [questionDraft, refreshTail]);

  async function interrupt() {
    if (!actions) return;
    const r = await env.api.post('/api/agent/keys', { agent: currentRef, keys: ['esc'] });
    if (r.status === 409 || r.data?.response?.outcome === 'target_changed') {
      env.toast('The agent changed or disappeared. Esc was not sent.');
      onTargetGone();
    } else if (r.ok) env.toast(`Interrupt: ${responseText(r.data && r.data.response)}`);
    else if (r.status !== 401) env.toast(`Interrupt not confirmed: ${describeError(r)} Check the screen before trying again.`);
  }

  // A new array only after a store change: the one-second age re-render must not rerun
  // the timeline's anchoring effect.
  const items = useMemo(() => (store ? store.items() : []), [store, version]);
  const waitingForAgent = actions && ((scope !== null && sending === scope)
    || (!stale && (live.state === 'busy' || awaitingStatus?.scope === scope)));
  const name = live && live.title ? String(live.title) : store && store.meta.header && store.meta.header.name ? String(store.meta.header.name)
    : scoped ? 'Peer agent' : route.id;
  const title = paneTitle(live, name);
  useEffect(() => {
    if (!implicit) document.title = `${title} · ${env.config.title}`;
  }, [title, implicit]);

  // Return through history when the entry behind this one is the app's; otherwise
  // replace this entry with the list rather than adding one.
  // A Timeline opened from a section falls back to that section.
  const back = () => {
    if (env.canGoBack()) window.history.back();
    else env.replaceHash(sectionReturn ? sectionHash(sectionReturn.id, sectionReturn.path) : '#/');
  };

  const preview = sheet?.type === 'file' && sheet.entry === entry ? sheet : null;
  const reader = preview ? preview.returnTo : sheet;
  return html`<main class=${cx('page', 'detail-page', activeTab === 'term' && 'detail-term')}
    onClick=${openFile}
    aria-label="Agent detail" tabindex="-1" ref=${pane}>
    <header class="app-header detail-header" id="detail-header">
      <div class="header-row detail-summary">
        ${(showBack || sectionReturn) && html`<button type="button" class="icon-button" id="detail-back"
          aria-label=${sectionReturn ? `Back to ${sectionReturn.label}` : 'Back'} title=${sectionReturn ? `Back to ${sectionReturn.label}` : null} onClick=${back}>‹</button>`}
        <div class="header-main">
          <h1 class="header-title" title=${title}>${title}</h1>
          ${live ? html`<${StateBadge} row=${live} />` : null}
        </div>
        <button type="button" class="icon-button" id="detail-information-toggle"
          aria-label=${`${informationOpen ? 'Hide' : 'Show'} agent information`} aria-expanded=${String(informationOpen)} aria-controls="detail-information"
          onClick=${() => { if (beforeResize.current) beforeResize.current(); setInformationOpen((open) => !open); }}>
          <span aria-hidden="true">ⓘ</span>
        </button>
        ${actions && currentRef ? html`<button type="button" class="icon-button" id="overflow-button" aria-label="More actions" aria-haspopup="dialog"
          onClick=${() => setSheet({ type: 'overflow' })}>⋯</button>` : null}
      </div>
      <section id="detail-information" class="detail-information" aria-label="Agent information" tabindex="0" hidden=${!informationOpen}>
        <div class="information-body">
          ${store && store.meta.header_html ? html`<${ServerHtml} html=${store.meta.header_html} class="header-html" id="detail-header-html" />`
            : !store && Array.isArray(listRows) && !listRow?.run ? html`<p class="information-empty">No recorded run.</p>` : null}
          <${UsageColumn} display=${usage && usage.data && usage.data.display}
            stale=${!!usage && ['retrying', 'offline', 'error'].includes(usage.status)}
            error=${usage && !usage.data && usage.error ? describeError(usage.error) : null} />
        </div>
      </section>
      <div class="segmented" role="tablist" aria-label="Agent views">
        ${['timeline', 'term', 'details'].map((t) => html`<button type="button" role="tab" id=${`tab-${t}`} aria-controls=${`panel-${t}`}
          aria-selected=${activeTab === t ? 'true' : 'false'} class=${cx('segment', activeTab === t && 'segment-active')}
          disabled=${t === 'term' && !actions} onClick=${() => setTab(t)}>${t[0].toUpperCase()}${t.slice(1)}</button>`)}
      </div>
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
        actions=${html`<button type="button" class="link-button" onClick=${refreshTarget}>Retry</button>`}>${freshnessText(lookup, now)}<//>` : null}
      ${usesList && !listRow ? html`<${Banner} id="banner-no-run" tone="info">${listRows ? 'This agent is not running.' : 'Looking for this agent…'}<//>` : null}
    </div>
    <div class=${cx('detail-body', stale && 'is-stale')}>
      <div id=${`panel-${activeTab}`} role="tabpanel" aria-labelledby=${`tab-${activeTab}`} class="panel">
        ${activeTab === 'timeline' ? html`<${Timeline} items=${items} stale=${stale} live=${timelineLive} draft=${questionDraft?.key === questionKey ? questionDraft : null} changeDraft=${setQuestionDraft} submit=${submitQuestion} memory=${memory} loaded=${!store || store.loaded || store.confirmed} waitingForAgent=${waitingForAgent} layoutKey=${informationOpen} beforeResize=${beforeResize}
          earlier=${store && !!store.earlierRequest()} loadingEarlier=${loadingEarlier} onEarlier=${loadEarlier}
          onRespondInTerminal=${needsTerminal ? () => setTab('term') : null}
          onTools=${(item) => setSheet({ type: 'tools', item })} onEvent=${(item) => setSheet({ type: 'event', item })} />` : null}
        ${activeTab === 'term' ? (actions ? html`<${TermPanel} key=${JSON.stringify(currentRef)} env=${env}
          target=${currentRef} onTargetGone=${onTargetGone} />` : html`<p class="empty">No live agent to read.</p>`) : null}
        ${activeTab === 'details' ? html`<div class="details-panel">
          ${store && store.meta.details_html ? html`<${ServerHtml} html=${store.meta.details_html} class="details-html" id="details" />` : html`<p class="empty">No details yet.</p>`}
          <div class="details-nav">
            ${store && store.lineageRequest('previous') ? html`<button type="button" class="button" id="details-previous" onClick=${() => openLineage('previous')}>Previous run</button>` : null}
            ${store && store.lineageRequest('origin') ? html`<button type="button" class="button" id="details-origin" onClick=${() => openLineage('origin')}>Original run</button>` : null}
            ${store ? html`<button type="button" class="button" id="details-latest" onClick=${followLatest}>Latest</button>` : null}
          </div>
        </div>` : null}
      </div>
    </div>
    ${route.bind && live && !(scoped && unavailable) ? html`<footer class="composer-dock">
      ${!scoped ? html`<${StaleSubmissions} env=${env} agentId=${route.id} current=${currentRef} canPrompt=${actions && !!live.can_prompt} />` : null}
      <${Composer} env=${env} live=${live} target=${currentRef} enabled=${actions}
        onTargetChanged=${(state) => state === 'incompatible' ? onTargetGone() : refreshTarget()} />
    </footer>` : null}
    ${((route.bind && !scoped && !live) || scopedRecovery) ? html`<${StaleSubmissions} env=${env}
      agentId=${route.id} scoped=${recoverScoped} dock=${true} />` : null}
    ${actions && sheet?.type === 'overflow' ? html`<${OverflowSheet} env=${env} live=${live} target=${currentRef} onClose=${() => setSheet(null)}
      onManage=${manage ? (type) => setSheet({ type, agent: currentRef, entry }) : null}
      onInterrupt=${() => setSheet({ type: 'interrupt' })} onKeys=${() => setSheet({ type: 'keys' })} onTargetGone=${onTargetGone} />` : null}
    ${manage && ['dupe', 'fork'].includes(sheet?.type) && sheet.entry === entry && sameTarget(sheet.agent, currentRef) ? html`<${StartSheet}
      env=${env} operation=${sheet.type} agent=${sheet.agent} onClose=${() => setSheet(null)}
      onLaunched=${(launch) => { setPendingLaunch({ launch, entry: sheet.entry }); setSheet(null); refreshAgents(); }} />` : null}
    ${manage && sheet?.type === 'move' && sameTarget(sheet.agent, currentRef) ? html`<${MoveSheet} env=${env} live=${live} agent=${sheet.agent}
      onClose=${() => setSheet(null)} onMove=${onMove} />` : null}
    ${manage && sheet?.type === 'close' && sameTarget(sheet.agent, currentRef) ? html`<${CloseSheet} env=${env} live=${live} agent=${sheet.agent}
      onClose=${() => setSheet(null)} onCloseSubmit=${onCloseSubmit} />` : null}
    ${actions && sheet?.type === 'interrupt' ? html`<${ConfirmSheet} id="sheet-interrupt-confirm" title="Interrupt the agent?" danger=${true}
      message="This sends a single Esc key to the agent's terminal. It is not retried automatically."
      confirmLabel="Send Esc" confirmId="action-interrupt-confirm" onClose=${() => setSheet(null)} onConfirm=${interrupt} />` : null}
    ${actions && sheet?.type === 'keys' ? html`<${KeysSheet} env=${env} target=${currentRef} onClose=${() => setSheet(null)} onTargetGone=${onTargetGone} />` : null}
    ${reader?.type === 'tools' ? html`<${ToolsReaderSheet} env=${env} item=${reader.item} tz=${tz}
      onClose=${() => setSheet(null)} inactive=${!!preview} />` : null}
    ${reader?.type === 'event' ? html`<${EventReaderSheet} env=${env} item=${reader.item} tz=${tz}
      onClose=${() => setSheet(null)} inactive=${!!preview} />` : null}
    ${preview ? html`<${FilePreviewSheet} env=${env}
      key=${JSON.stringify([preview.run, preview.path])} run=${preview.run} path=${preview.path}
      opener=${preview.opener} fallbackFocusRef=${pane} onClose=${() => setSheet(preview.returnTo)} />` : null}
  </main>`;
}
