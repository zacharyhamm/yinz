// Agents pages: one session-scoped tab group at a time.
import { describeError, freshnessText, waitingAge } from '../api.js';
import { html, PluginActions, useState, useEffect, useLayoutEffect, useRef, useNow, ServerHtml, RowBadges, UnsentBadge, unsentLabel, paneTitle, stateLabel, QuickKeys, Banner, Loading, doneText, keyLabel, toneOf, plainClick, cx, FAILED } from './ui.js';
import { Sheet } from './sheets.js';
import { agentCardItems, cardDetail, controlTarget, detailHash, groupHash, isScopedPeer, validGroupId } from '../app-route.js';
import { LaunchWait } from './manage.js';
import { ShellMenu } from './shell.js';
import { WorkbenchBar } from './topbar.js';
import { Fragment } from '../vendor/preact.module.js';

function nonblank(value) {
  return typeof value === 'string' && value.trim() !== '';
}

function normalizeLabel(name) {
  return name.trim().replace(/\s+/g, ' ');
}

export function groupAgents(agents, seen) {
  const priority = (row) => {
    if (row.state === 'idle' && seen?.get(finishKey(row))?.rankFirst) return 0;
    return row.state === 'waiting' && row.waiting_for_answer ? 1 : 2;
  };
  const promptTime = (row) => row.last_prompt_at_ms ?? -Infinity;
  const groups = new Map();
  for (const row of agents) {
    const session = nonblank(row.tab_group_session) ? row.tab_group_session
      : nonblank(row.session) ? row.session : null;
    const id = row.tab_group?.id;
    const hasGroup = session !== null && validGroupId(id);
    const key = JSON.stringify([session, hasGroup ? id : null]);
    if (!groups.has(key)) {
      const name = hasGroup
        ? (nonblank(row.tab_group.name) ? row.tab_group.name : 'Unnamed tab group')
        : 'Tab group unavailable';
      groups.set(key, { key, name, session, id: hasGroup ? id : null, rows: [] });
    }
    groups.get(key).rows.push(row);
  }
  const labels = new Map();
  for (const group of groups.values()) {
    // Rank within each group. Equal or missing prompt times keep server order.
    group.rows.sort((a, b) => priority(a) - priority(b)
      || (promptTime(a) === promptTime(b) ? 0 : promptTime(b) - promptTime(a)));
    const label = JSON.stringify([group.session, normalizeLabel(group.name)]);
    const sameLabel = labels.get(label);
    if (sameLabel) {
      sameLabel.showId = sameLabel.id !== null;
      group.showId = group.id !== null;
    } else {
      labels.set(label, group);
    }
  }
  return [...groups.values()];
}

function sessionMarkers(groups) {
  const ownersByLabel = new Map();
  for (const { session } of groups) {
    if (session === null) continue;
    const label = normalizeLabel(session);
    if (!ownersByLabel.has(label)) ownersByLabel.set(label, new Set());
    ownersByLabel.get(label).add(session);
  }
  const markers = new Map();
  for (const owners of ownersByLabel.values()) {
    if (owners.size < 2) continue;
    [...owners].sort().forEach((owner, index) => markers.set(owner, `${index + 1} of ${owners.size}`));
  }
  return markers;
}

// Every waiting row counts, including rows without live controls, so a group's
// badge can differ from Next waiting (openable cards only) and the server's total.
function groupWaiting(group) {
  return group.rows.filter((row) => row.state === 'waiting').length;
}

// Peers can share a public ID and conversation. Track the full scoped identity
// when available. Older or ambiguous peers can have a ref with empty fields.
export function finishKey(row) {
  const ref = row.ref;
  return JSON.stringify(ref?.id && ref.kind && ref.session_id
    ? [ref.id, ref.kind, ref.session_id]
    : [row.detail_id ?? row.id, row.run, row.tab_group_session ?? row.session, ref?.kind, ref?.session_id]);
}

// An agent that still works this long after Esc went on, so a later end is its own.
const INTERRUPTED_MS = 10000;

/**
 * Which agents went from working to idle while the user looked at another one. `seen` is
 * what this returned for the last list, or null before the first, which only sets the
 * baseline. A mark lasts until its agent is the `open` row, stops being idle or leaves.
 * An interruption applies only until this task ends or the agent keeps working.
 */
export function trackFinished(seen, rows, { open = null, interruptions = new Map(), updatedAt, dataRequestId } = {}) {
  const next = new Map(rows.map((row) => {
    const key = finishKey(row);
    const before = seen?.get(key);
    const finished = row.state === 'idle' && row !== open && !!before
      && (before.finished || (before.state === 'busy' && !interruptions.has(key)));
    const { state, last_prompt_at_ms, waiting_for_answer } = row;
    return [key, { state, last_prompt_at_ms, waiting_for_answer, finished, rankFirst: finished }];
  }));
  // Suppress the transition above before retiring its interruption. A visibility
  // change can replay cached data, and a read started before Esc can finish later.
  for (const [key, { at, requestId }] of interruptions) {
    if (dataRequestId > requestId && (next.get(key)?.state !== 'busy' || updatedAt - at >= INTERRUPTED_MS)) {
      interruptions.delete(key);
    }
  }
  // Reading clears the badge, but only new activity should move the cards.
  const sameActivity = seen?.size === next.size && [...next].every(([key, value]) => {
    const before = seen.get(key);
    return before && before.state === value.state && before.last_prompt_at_ms === value.last_prompt_at_ms
      && before.waiting_for_answer === value.waiting_for_answer;
  });
  if (sameActivity) {
    let changed = false;
    for (const [key, value] of next) {
      const before = seen.get(key);
      value.rankFirst = before.rankFirst;
      changed ||= before.finished !== value.finished;
    }
    if (!changed) return seen;
  }
  return next;
}

export function isFinished(seen, row) {
  return row.state === 'idle' && !!seen?.get(finishKey(row))?.finished;
}

function GroupLabel({ group, marker, waiting = 0, finished = 0 }) {
  const { name, session, id, showId, rows } = group;
  return html`<span class="section-line"><span class="section-name">${name}</span>
    <span class="section-count">${` · ${rows.length}`}<span class="section-unit">${rows.length === 1 ? ' agent' : ' agents'}</span></span>
    ${waiting > 0 ? html`<span class="group-waiting"><span aria-hidden="true">! ${waiting}</span><span class="visually-hidden">, ${waiting} waiting</span></span>` : null}
    ${finished > 0 ? html`<span class="group-finished"><span aria-hidden="true">✓ ${finished}</span><span class="visually-hidden">, ${finished} finished</span></span>` : null}</span>
    <span class="section-session">${session === null ? 'Owning session unknown'
      : html`${marker ? `${marker} · ` : ''}Session <span class=${marker ? 'section-session-spelling' : null}>${session}</span>${showId ? ` · Group ${id}` : ''}`}</span>`;
}

// The phone and split picker supplies its own navigation landmark. The desktop
// panel is already a labelled landmark, so its list is a plain container.
function GroupLinks({ groups, markers, pageKey, onPick, finished = () => false, landmark = true }) {
  const links = groups.map((group) => html`<a key=${group.key} class="button group-link" href=${groupHash(group.key)} title=${group.name}
    aria-current=${group.key === pageKey ? 'page' : null} onClick=${onPick}>
    <${GroupLabel} group=${group} marker=${markers.get(group.session)} waiting=${groupWaiting(group)}
      finished=${group.rows.filter(finished).length} />
  </a>`);
  return landmark ? html`<nav class="group-links" aria-label="Tab groups">${links}</nav>`
    : html`<div class="group-links">${links}</div>`;
}

function cardKeys(config) {
  const preferred = ['1', '2', 'esc'].filter((k) => config.quick_keys.includes(k));
  return preferred.length ? preferred : config.quick_keys.slice(0, 3);
}

const CARD_SELECTOR = ':scope > .agent-section > .agent-cards > .agent-card';
const CARD_CONTROLS = {
  main: ':scope > a.agent-open-area',
  plugin: ':scope > .card-sections > a',
  next: ':scope > .card-waiting-next',
  open: ':scope > .card-actions > a.agent-open',
  key: ':scope > .card-actions > .quick-keys > button.quick-key',
};

function revealOffset(control, header) {
  const rect = control.getBoundingClientRect();
  const pane = control.closest('.split-view > .list-page');
  const paneTop = pane ? pane.getBoundingClientRect().top + pane.clientTop : 0;
  const paneBottom = pane ? paneTop + pane.clientHeight : window.innerHeight;
  const chromeBottom = Math.max(paneTop, header?.getBoundingClientRect().bottom ?? 0);
  const heading = control.closest('.agent-section')?.querySelector(':scope > .section-title');
  const headingRect = heading?.getBoundingClientRect();
  const pinnedBottom = headingRect?.top <= chromeBottom + 1 ? headingRect.bottom : chromeBottom;
  const viewport = window.visualViewport;
  const viewportTop = viewport?.offsetTop ?? 0;
  const top = Math.max(viewportTop, chromeBottom, pinnedBottom);
  const bottom = Math.min(paneBottom, viewportTop + (viewport?.height ?? window.innerHeight));
  if (!rect.height || top >= bottom) return null;
  if (rect.top < top - 1) return rect.top - top;
  if (rect.height > bottom - top) return rect.top >= bottom ? rect.top - top : 0;
  return rect.bottom > bottom + 1 ? rect.bottom - bottom : 0;
}

// The desktop list owns its scrollport. On phones the document scrolls.
export function listScrollPort() {
  return document.querySelector('.split-view > .list-page') ?? document.scrollingElement;
}

export function visibleListPosition() {
  const pane = document.querySelector('.list-page');
  return pane ? { top: listScrollPort().scrollTop, group: pane.dataset.listGroup, filter: pane.dataset.listFilter } : null;
}

function revealControl(control, header) {
  const offset = revealOffset(control, header);
  if (offset) listScrollPort().scrollBy({ top: offset, behavior: 'instant' });
}

function focusAndReveal(control, header) {
  control.focus({ preventScroll: true });
  revealControl(control, header);
}

function captureCardFocus(main, header) {
  const control = document.activeElement;
  const card = control?.closest('.agent-card');
  if (!card || card.parentElement?.parentElement?.parentElement !== main) return null;
  const kind = Object.keys(CARD_CONTROLS).find((kind) =>
    [...card.querySelectorAll(CARD_CONTROLS[kind])].includes(control));
  if (!kind) return null;
  return {
    control, kind, identity: card.dataset.agentRef, href: control.getAttribute('href'), key: control.dataset.key,
    wasVisible: revealOffset(control, header) === 0,
  };
}

export function visibleListCardControl() {
  const main = document.activeElement?.closest('.list-main');
  if (!main) return null;
  const focus = captureCardFocus(main, document.querySelector('#list-header, #tab-groups-panel.group-panel-pinned'));
  return focus?.wasVisible ? focus.control : null;
}

function matchingCardControl(main, { identity, kind, key }) {
  if (!identity) return null;
  const cards = [...main.querySelectorAll(CARD_SELECTOR)].filter((card) => card.dataset.agentRef === identity);
  if (cards.length !== 1) return null;
  const matches = [...cards[0].querySelectorAll(CARD_CONTROLS[kind])]
    .filter((candidate) => candidate.dataset.key === key && !candidate.matches(':disabled'));
  return matches.length === 1 ? matches[0] : null;
}

function restoreCardFocus(main, header, focus) {
  if (!focus || (document.activeElement !== document.body && document.activeElement !== focus.control)) return;
  let control = matchingCardControl(main, focus);
  if (!focus.identity && focus.href && main.contains(focus.control) &&
    !focus.control.closest('.agent-card')?.dataset.agentRef &&
    focus.control.getAttribute('href') === focus.href) {
    control = focus.control;
  }
  if (!control) {
    if (document.activeElement === focus.control) focus.control.blur();
    return;
  }
  if (document.activeElement !== control) control.focus({ preventScroll: true });
  if (focus.wasVisible && document.activeElement === control) {
    revealControl(control, header);
  }
}

// Return the scroll adjustment for a link outside the sheet or panel body's scrollport.
function hiddenGroupLinkOffset(link, body) {
  const rect = link.getBoundingClientRect();
  if (!rect.height || !body.clientHeight) return null;
  const top = body.getBoundingClientRect().top + body.clientTop;
  const bottom = top + body.clientHeight;
  if (rect.bottom <= top) return rect.top - top;
  if (rect.top >= bottom) return Math.min(rect.top - top, rect.bottom - bottom);
  return 0;
}

/**
 * Where Next goes: the first of `agents` ({ row }) after row `from` in the displayed
 * `order`, wrapping to the first. `from` may have stopped waiting.
 */
export function waitingAfter(order, agents, from) {
  const at = order.indexOf(from);
  return agents.find(({ row }) => order.indexOf(row) > at) ?? agents[0] ?? null;
}

/**
 * Openable waiting agents in the groups the list does not show, `limit` of them at
 * first. An agent that stops waiting under the mouse leaves its row's space (see
 * useSteadyOrder). Without `onOpen` the rows are plain links.
 */
// How long a moved card ignores presses that were aimed at what was there before.
const SETTLE_MS = 400;

/**
 * A list update can move the cards, or give one its quick keys, just as a finger comes
 * down, and a key on the wrong card answers the wrong agent. Returns a capturing click
 * handler that drops presses, but not keyboard activation, on quick keys that just moved
 * on screen or appeared. Links still open: the wrong page is easy to leave.
 */
function useSettledKeys(main, pageKey, onDrop) {
  const movedAt = useRef(new WeakMap()); // .quick-keys -> when it last moved
  const update = useRef(null); // where the keys were before an update not yet settled
  const shown = useRef(undefined);
  const frame = useRef(0);
  const tops = () => new Map([...main.current.querySelectorAll('.agent-card .quick-keys')]
    .map((keys) => [keys, keys.getBoundingClientRect().top]));
  // Read before the commit. Another render in the same frame keeps the first positions.
  if (main.current && shown.current === pageKey) update.current ??= tops();
  // When something above the screen changes, the browser scrolls to keep the cards in
  // place, so compare once it has.
  const settle = () => {
    const before = update.current;
    update.current = null;
    if (!before || !main.current) return;
    for (const [keys, top] of tops()) {
      if (!(Math.abs(before.get(keys) - top) <= 4)) movedAt.current.set(keys, performance.now());
    }
  };
  useLayoutEffect(() => {
    if (shown.current !== pageKey) update.current = null;
    shown.current = pageKey;
    cancelAnimationFrame(frame.current);
    frame.current = requestAnimationFrame(settle);
  });
  useLayoutEffect(() => () => cancelAnimationFrame(frame.current), []);
  return (event) => {
    const key = event.detail > 0 && event.target.closest('.quick-key');
    if (!key) return;
    // The second press of a double-click could answer the agent's next request.
    const repeated = event.detail > 1;
    settle();
    if (!repeated && !(performance.now() - movedAt.current.get(key.closest('.quick-keys')) < SETTLE_MS)) return;
    event.preventDefault();
    event.stopPropagation();
    if (!repeated) onDrop();
  };
}

/**
 * What the prompt box of each target still holds (`summary` in submission.js), in the same
 * order. Every keystroke changes a draft, so the list renders again only when a summary does.
 */
function useUnsent(env, targets) {
  const read = (target) => target && env.submissions.summary(target);
  const shown = targets.map(read);
  const last = useRef(null);
  last.current = { targets, shown };
  const [, setVersion] = useState(0);
  useLayoutEffect(() => env.submissions.subscribe(({ id }) => {
    const { targets, shown } = last.current;
    if (targets.some((target, index) => target?.id === id && read(target) !== shown[index])) setVersion((n) => n + 1);
  }), []);
  return shown;
}

function WaitingElsewhere({ agents, session, limit, onOpen, onFollow }) {
  const [all, setAll] = useState(false);
  const shown = all ? agents : agents.slice(0, limit);
  const more = agents.length - limit;
  return html`<section class="waiting-elsewhere" id="waiting-elsewhere" aria-labelledby="waiting-elsewhere-title">
    <h2 class="waiting-elsewhere-title" id="waiting-elsewhere-title">Needs you in other groups</h2>
    <ul class="waiting-rows">
      ${shown.map((agent) => {
        const { row, href, identity, group, age, unsent } = agent;
        if (!row) return html`<li key=${JSON.stringify([identity, null])}><span class="waiting-row waiting-row-gone">No longer waiting</span></li>`;
        const title = paneTitle(row, row.title || row.id);
        const place = group.session === session ? group.name : `${group.name} · ${group.session ?? 'session unknown'}`;
        // Keyed by agent, not href: a new run changes the href and must not drop the focus.
        return html`<li key=${JSON.stringify([identity, 'waiting'])}><a class=${cx('waiting-row', unsentLabel(unsent) && 'waiting-row-unsent')} href=${href} data-waiting-ref=${identity}
          aria-label=${[`Open ${title}`, ...(age ? [age.spoken] : []), unsentLabel(unsent), place].filter(Boolean).join(', ')}
          onClick=${(event) => {
            if (!plainClick(event)) return;
            if (!onOpen) {
              onFollow(agent);
              return;
            }
            event.preventDefault();
            onOpen(agent);
          }}>
          <span class="waiting-row-title" title=${title}>${title}</span>
          <${UnsentBadge} summary=${unsent} />
          <span class="waiting-row-group" title=${place}>${place}</span>
          <span class="waiting-row-age">${age ? age.label : ''}</span>
        </a></li>`;
      })}
    </ul>
    ${more > 0 ? html`<button type="button" class="link-button waiting-more" id="waiting-more" aria-expanded=${String(all)}
      onClick=${() => setAll(!all)}>${all ? 'Show fewer' : `Show ${more} more`}</button>` : null}
  </section>`;
}

// How long a still mouse keeps the cards in place. A pointer parked on the list
// must not freeze the order for good.
const HOLD_MS = 30000;

/**
 * From 720 px: while the mouse moves over the list, a poll cannot reorder the cards,
 * so a click lands on the agent it was aimed at. New agents join at the end. The
 * waiting agents above the cards keep their order as their ages change. While
 * pointing, defer adding or removing their rows so the cards don't shift.
 * Returns the shown group's rows in display order, a function that holds the waiting
 * agents, and the list's pointer handlers.
 */
function useSteadyOrder({ enabled, pageKey, rows, idOf, visiblePeers }) {
  const [pointing, setPointing] = useState(false);
  const timer = useRef(0);
  const held = useRef(null);
  const release = () => {
    window.clearTimeout(timer.current);
    setPointing(false);
  };
  useLayoutEffect(() => release, [enabled, pageKey]);
  const ids = rows.map(idOf);
  const unique = new Set(ids).size === ids.length;
  let shown = rows;
  if (enabled && pointing && unique && held.current?.pageKey === pageKey) {
    const places = new Map(held.current.ids.map((id, index) => [id, index]));
    const place = (row) => places.get(idOf(row)) ?? Infinity;
    // The sort is stable, so new agents keep the group's order among themselves.
    shown = rows.map((row) => [place(row), row]).sort(([a], [b]) => (a === b ? 0 : a - b)).map(([, row]) => row);
  }
  useLayoutEffect(() => {
    held.current = unique ? { pageKey, ids: shown.map(idOf) } : null;
  });
  const holding = enabled && pointing;
  const slots = useRef(null);
  let shownAgents = null;
  useLayoutEffect(() => {
    // An ended wait reserves space during the hold, but can never match a new wait.
    const places = shownAgents.map(({ row, slot, scoped, identity }) => row ? { slot, scoped, identity } : { identity });
    const active = places.filter((place) => place.slot);
    slots.current = new Set(active.map(({ slot }) => slot)).size === active.length ? { pageKey, places } : null;
  });
  const holdAgents = (agents) => {
    shownAgents = agents;
    if (slots.current && slots.current.pageKey === pageKey) {
      // Follow a known peer across a rename, even if its old session name is reused.
      // A new conversation in the same pane can still match by owner and pane ID.
      const peers = new Set(slots.current.places.map((place) => place.scoped).filter(Boolean));
      const matchKey = ({ slot, scoped }) => peers.has(scoped) ? scoped : slot;
      const present = new Map(shownAgents.map((agent) => [matchKey(agent), agent]));
      if (present.size !== shownAgents.length) return shownAgents;
      shownAgents = [];
      for (const place of slots.current.places) {
        // A peer still visible elsewhere may have stopped waiting while its old name was reused.
        const key = visiblePeers.has(place.scoped) ? place.scoped : place.slot;
        const agent = present.get(key);
        if (agent || holding) shownAgents.push(agent ?? place);
        present.delete(key);
      }
      if (!holding) shownAgents.push(...present.values());
    }
    return shownAgents;
  };
  return [shown, holdAgents, enabled ? {
    onPointerMove: (event) => {
      if (event.pointerType !== 'mouse') return;
      window.clearTimeout(timer.current);
      timer.current = window.setTimeout(release, HOLD_MS);
      if (!pointing) setPointing(true);
    },
    // A touch leaves before its click, so releasing here would move the cards under a tap.
    onPointerLeave: (event) => {
      if (event.pointerType === 'mouse') release();
    },
  } : null];
}

function AgentCard({ row, session, href, identity, current, desktop, env, onKeys, onNext, busy, reopenRejected, age, finished, unsent }) {
  const waiting = row.state === 'waiting';
  const items = agentCardItems(row.plugin_cards, env.config.sections, controlTarget(row, session));
  const badgeText = Array.isArray(row.badges) ? row.badges.map((badge) => badge?.text).filter(nonblank) : [];
  const openLabel = [`Open ${paneTitle(row, row.title || row.id)}`, finished ? 'Finished' : stateLabel(row.state),
    ...(nonblank(row.model) ? [`Model ${row.model}`] : []), ...(nonblank(row.effort) ? [`Effort ${row.effort}`] : []),
    ...(age ? [age.spoken] : []), ...(unsentLabel(unsent) ? [unsentLabel(unsent)] : []), ...badgeText].join(', ');
  const onOpen = reopenRejected && ((event) => {
    if (plainClick(event)) reopenRejected();
  });
  const content = html`<${ServerHtml} html=${row.html} class="card-html" />
    <${RowBadges} row=${row} peerSession=${session ?? 'unavailable'} age=${age} finished=${finished} unsent=${unsent} />
    ${!href ? html`<span class="hint">${nonblank(row.prompt_unavailable) ? row.prompt_unavailable
      : 'Live controls are unavailable. Refresh Agents to try again.'}</span>` : null}`;
  return html`<li class=${cx('agent-card', `card-${row.state || 'unknown'}`, row.wait_needs_a_person && 'card-needs-person')} data-agent-id=${row.id} data-agent-ref=${identity}>
    ${href ? html`<a class="card-main agent-open-area" href=${href} onClick=${onOpen} aria-current=${current ? 'page' : null} aria-label=${openLabel}>${content}</a>`
      : html`<div class="card-main">${content}</div>`}
    ${items.length ? html`<div class="card-sections">${items.map(({ key, text, href, badge }) => href
      ? html`<a key=${key} data-key=${key} href=${href} class=${badge ? 'badge' : null}
          onClick=${(event) => {
            if (plainClick(event)) env.rememberCard({ identity, key, href });
          }}>${text}</a>`
      : html`<span key=${key} class=${badge ? 'badge' : null}>${text}</span>`)}
      ${identity && !reopenRejected ? html`<${PluginActions} api=${env.api} items=${items} overflow />` : null}
    </div>` : null}
    ${onNext ? html`<button type="button" class="link-button card-waiting-next"
      aria-label="Next waiting agent" onClick=${onNext}>${desktop ? 'Next ›' : 'Next waiting agent'}</button>` : null}
    ${waiting ? html`<div class="card-actions">
      <${QuickKeys} keys=${cardKeys(env.config)} disabled=${busy || !identity} label=${`Quick keys for ${row.title || 'agent'}`}
        onKey=${(k) => onKeys(row, k)} />
      ${href ? html`<a class="button agent-open" href=${href} onClick=${onOpen}>Open</a>` : null}
    </div>` : null}
  </li>`;
}

// AgentPages owns Start agent: `start` opens it (null while a launch wait runs
// here or any inspector task is busy), and `launch` is this entry's launch wait.
// `finished` says whether a row's agent finished while the user looked elsewhere.
export function ListView({ env, state, refresh, agentsRequestId, setWaitingForLaunch, agents, groups, selected, currentRow, route, wide, desktop, waiting, listJump, resizePosition, consumeResizePosition, peerStatus, rejectPeer, reopenPeer,
  launch, endLaunch, start, startActive, finished = () => false }) {
  const { groupKey, navigation } = route;
  const detail = route.view === 'detail' ? route : null;
  const now = useNow(1000);
  const [siri, setSiri] = useState(false);
  const [menu, setMenu] = useState(false);
  const [picker, setPicker] = useState(false);
  const [confirmAll, setConfirmAll] = useState(false);
  // In memory only, and only on desktop. Global counts and Next waiting ignore it.
  const returningCard = navigation?.from === 'section' ? navigation.position?.card : null;
  const [cardFilter, setCardFilter] = useState(returningCard ? navigation.position.filter ?? 'all' : 'all');
  const [panelPinned, setPanelPinned] = useState(false);
  const filter = desktop ? cardFilter : 'all';
  const pickerFocus = useRef(null);
  useLayoutEffect(() => {
    if (!desktop) return;
    setMenu(false);
    setSiri(false);
    setConfirmAll(false);
    // The desktop panel replaces the picker. Its focused choice moves to the panel.
    if (picker) {
      pickerFocus.current = document.activeElement?.closest('#sheet-groups .group-link')?.getAttribute('href') ?? null;
      setPicker(false);
    }
  }, [desktop]);
  const [busyKeys, setBusyKeys] = useState({});
  const data = state?.data;
  const hasData = !!data;
  const markers = sessionMarkers(groups);
  const pageKey = groupKey ?? selected?.key;
  const resizeTop = resizePosition?.group === pageKey ? resizePosition?.top : undefined;
  const historyTop = navigation?.position?.group === pageKey ? navigation?.position?.top : undefined;
  const cards = new Map();
  const bindings = new Map();
  const publicIds = new Map();
  const visiblePeers = new Set();
  for (const row of agents) {
    publicIds.set(row.id, (publicIds.get(row.id) || 0) + 1);
    const route = cardDetail(row, data.session, env.agentTabs);
    const href = route && detailHash(route);
    const target = controlTarget(row, data.session);
    const binding = target ? JSON.stringify(target) : null;
    if (binding) bindings.set(binding, (bindings.get(binding) || 0) + 1);
    const scoped = route?.bind && isScopedPeer(route.id) ? route.id : null;
    if (scoped) visiblePeers.add(scoped);
    cards.set(row, { href, target, binding, scoped });
  }
  // The open agent's own prompt box shows its draft. A stored run has no prompt box.
  const summaries = useUnsent(env, agents.map((row) => cards.get(row).target));
  const unsent = new Map(agents.map((row, index) =>
    [row, row === currentRow && detail?.bind !== false && summaries[index] === 'draft' ? null : summaries[index]]));
  // An agent's binding changes when its conversation starts or restarts, so it only
  // tells apart rows that share a public ID.
  const [selectedRows, holdAgents, holdHandlers] = useSteadyOrder({
    enabled: wide, pageKey, rows: selected?.rows ?? [], visiblePeers,
    idOf: (row) => publicIds.get(row.id) === 1 ? row.id : cards.get(row).binding ?? row.id,
  });
  const identityOf = (row) => {
    const { binding, href } = cards.get(row);
    return bindings.get(binding) === 1 ? binding : href;
  };
  // The shown group contributes its displayed order, which revealWaiting indexes.
  const waitingAgents = groups.flatMap((group) => (group === selected ? selectedRows : group.rows)
    .filter((row) => row.state === 'waiting' && cards.get(row).href)
    .map((row) => ({ row, href: cards.get(row).href, group, key: group.key, identity: identityOf(row) })));
  const ageOf = (row) => row.state === 'waiting' ? waitingAge(row, data.now_ms, state.updatedAt, now) : null;
  const reportedAt = ({ row, age }) => age ? row.last_hook_at_ms : Infinity;
  const waitingElsewhere = holdAgents(waitingAgents.filter((agent) => agent.key !== pageKey)
    .map((agent) => ({ ...agent, age: ageOf(agent.row), unsent: unsent.get(agent.row),
      slot: JSON.stringify([agent.group.session, agent.row.pane_id]), scoped: cards.get(agent.row).scoped }))
    .sort((a, b) => (reportedAt(a) === reportedAt(b) ? 0 : reportedAt(a) - reportedAt(b))));
  const singleSession = desktop && groups.length > 0 && markers.size === 0
    && groups.every((group) => group.session === data.session && !group.showId);
  const pageWaiting = waitingAgents.filter((agent) => agent.key === pageKey);
  const header = useRef(null);
  const panel = useRef(null);
  const pinned = useRef(false);
  const main = useRef(null);
  const settledKeys = useSettledKeys(main, pageKey, () => env.toast('The list just moved. No key was sent.'));
  const launchBanner = useRef(null);
  const showPanel = desktop && groups.length > 0;
  // The pinned chrome above the cards: the Agents bar on phones and split, the
  // Tab Groups panel on desktop while it is pinned, otherwise nothing.
  const chrome = () => (pinned.current && panel.current) || header.current;
  // The group heading sticks below the Agents bar, whose height follows the safe area and wrapping.
  // A constructed stylesheet carries the measurements, so the page keeps no inline styles
  // (CSP style-src 'self'). Border boxes include the bar's safe-area padding. Browsers
  // without constructed stylesheets (Safari before 16.4) keep app.css's one-row estimate
  // and an unpinned desktop panel.
  // The desktop panel pins only while it and the group heading take at most half the
  // list pane. Neither input depends on the pinned state, because the panel's cap
  // applies either way, so the decision cannot oscillate. It is applied here, with
  // the header height, so the sticky offsets and reveal geometry never lag behind it.
  useLayoutEffect(() => {
    if (!('adoptedStyleSheets' in document)) return undefined;
    const pane = main.current.parentElement;
    const heading = main.current.querySelector(':scope > .agent-section > .section-title');
    const sheet = new CSSStyleSheet();
    document.adoptedStyleSheets.push(sheet);
    const measure = () => {
      const headingHeight = heading?.getBoundingClientRect().height ?? 0;
      const box = panel.current;
      let bar;
      if (box) {
        const height = box.getBoundingClientRect().height;
        pinned.current = height + headingHeight <= pane.clientHeight / 2;
        box.classList.toggle('group-panel-pinned', pinned.current);
        setPanelPinned(pinned.current);
        bar = pinned.current ? height : 0;
      } else {
        pinned.current = false;
        bar = header.current?.getBoundingClientRect().height ?? 0;
      }
      sheet.replaceSync(`.list-page { --list-header-height: ${bar}px; --list-sticky-height: ${bar + headingHeight}px; }`);
    };
    const observer = new ResizeObserver(measure);
    for (const node of [header.current, panel.current, heading]) {
      if (node) observer.observe(node, { box: 'border-box' });
    }
    if (panel.current) observer.observe(pane);
    measure();
    return () => {
      observer.disconnect();
      pinned.current = false;
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter((candidate) => candidate !== sheet);
    };
  }, [desktop, pageKey, !!selected, showPanel]);
  useLayoutEffect(() => {
    // Not from someone who went on typing while the start was on its way.
    if (launch && !document.activeElement?.closest('textarea, input, select')) focusAndReveal(launchBanner.current, chrome());
  }, [launch]);
  const previousJump = useRef(null);
  const pendingJump = useRef(null);
  const previousPage = useRef(pageKey);
  const handledNavigation = useRef(null);
  const restoringHistory = historyTop !== undefined && handledNavigation.current !== navigation;
  const previousData = useRef(null);
  // Capture focus before reconciliation, while the old cards and group links still exist.
  const dataChanged = data && data !== previousData.current;
  // The end of a pointer hold also moves cards and waiting rows, without new data.
  const order = JSON.stringify([selectedRows.map((row) => cards.get(row).binding ?? row.id),
    waitingElsewhere.map((agent) => [agent.identity, !!agent.row])]);
  const previousOrder = useRef(null);
  const listChanged = dataChanged || order !== previousOrder.current;
  const cardFocus = listChanged && pageKey === previousPage.current && main.current
    ? captureCardFocus(main.current, chrome())
    : null;
  const pickerSheet = dataChanged && picker ? document.getElementById('sheet-groups') : null;
  // The open picker owns the group links; otherwise the desktop panel does.
  const groupBody = pickerSheet ? pickerSheet.querySelector('.sheet-body')
    : dataChanged ? panel.current?.querySelector('.group-panel-body') : null;
  const focusedGroup = groupBody?.querySelector('.group-link:focus');
  const groupHref = focusedGroup?.getAttribute('href');
  const groupLinkWasVisible = focusedGroup && hiddenGroupLinkOffset(focusedGroup, groupBody) === 0;
  const elsewhereFocus = listChanged && document.activeElement?.closest('#waiting-elsewhere') ? document.activeElement : null;
  const elsewhereRef = elsewhereFocus?.dataset.waitingRef;

  useLayoutEffect(() => {
    previousData.current = data;
    previousOrder.current = order;
    restoreCardFocus(main.current, chrome(), cardFocus);
    // A card the Waiting filter now hides cannot keep focus. Keep it in the list.
    if (cardFocus && filter === 'waiting' && document.activeElement === document.body) {
      main.current.focus({ preventScroll: true });
    }
    // The focused agent in another group moved in the list, or left it.
    if (elsewhereFocus && document.activeElement === document.body) {
      const moved = elsewhereRef && [...main.current.querySelectorAll('a.waiting-row')]
        .find((link) => link.dataset.waitingRef === elsewhereRef);
      (moved || main.current).focus({ preventScroll: true });
    }
    const active = document.activeElement;
    if (!groupHref || (active !== document.body && active !== focusedGroup)) return;
    if (!groupBody.isConnected) {
      // The panel left with the last group.
      if (!pickerSheet && active === document.body) main.current.focus({ preventScroll: true });
      return;
    }
    const links = [...groupBody.querySelectorAll('.group-link')];
    const link = links.find((candidate) => candidate.getAttribute('href') === groupHref);
    if (!link) {
      const fallback = pickerSheet ? pickerSheet.querySelector('.sheet-close')
        : links.find((candidate) => candidate.getAttribute('aria-current') === 'page') ?? main.current;
      fallback?.focus({ preventScroll: true });
      return;
    }
    if (active !== link) link.focus({ preventScroll: true });
    if (groupLinkWasVisible && document.activeElement === link) {
      const offset = hiddenGroupLinkOffset(link, groupBody);
      if (offset) groupBody.scrollBy({ top: offset, behavior: 'instant' });
    }
  }, [data, pageKey, order]);

  // Entering desktop closed the picker. Its unmount cleanup has already restored
  // focus to the departed opener or main, so this runs after it.
  useLayoutEffect(() => {
    const href = pickerFocus.current;
    if (href === null || picker || !desktop) return;
    pickerFocus.current = null;
    const links = [...(panel.current?.querySelectorAll('.group-link') ?? [])];
    const link = links.find((candidate) => candidate.getAttribute('href') === href)
      ?? links.find((candidate) => candidate.getAttribute('aria-current') === 'page');
    if (!link) return;
    link.focus({ preventScroll: true });
    const body = link.closest('.group-panel-body');
    const offset = hiddenGroupLinkOffset(link, body);
    if (offset) body.scrollBy({ top: offset, behavior: 'instant' });
  }, [picker, desktop]);

  useLayoutEffect(() => {
    const previous = previousPage.current;
    previousPage.current = pageKey;
    if (!navigation || handledNavigation.current === navigation) return;
    const { pushed, position } = navigation;
    // Back from Detail may remount the list and need a fresh response before it can scroll.
    if (position && !hasData) return;
    handledNavigation.current = navigation;
    const jump = pendingJump.current;
    pendingJump.current = null;
    if (historyTop !== undefined || (pushed && !detail)) {
      listScrollPort().scrollTo({ top: historyTop ?? 0, behavior: 'instant' });
    }
    if (returningCard) {
      // The inspector owns the return when its link opened the section.
      if (returningCard.detail) {
        if ((!wide || !currentRow) && document.activeElement === document.body) main.current.focus({ preventScroll: true });
        return;
      }
      const link = historyTop !== undefined && matchingCardControl(main.current, { ...returningCard, kind: 'plugin' });
      if (link && link.getAttribute('href') === returningCard.href) focusAndReveal(link, chrome());
      else main.current.focus({ preventScroll: true });
      return;
    }
    // Leaving a section unmounts the control that was used, including at #/.
    if (navigation.from === 'section' && !detail) {
      main.current.focus({ preventScroll: true });
      return;
    }
    // Next opened an agent in another group beside the list: its card takes the focus.
    if (wide && detail && pushed && jump?.key === pageKey) {
      const candidate = matchWaiting(jump);
      if (candidate && document.activeElement !== waitingLink(candidate)) revealWaiting(candidate);
      return;
    }
    if (detail || groupKey === undefined) return;
    if (pageKey === previous || picker || menu || confirmAll) return;
    if (pushed && jump?.key === pageKey) {
      const candidate = matchWaiting(jump);
      if (candidate && revealWaiting(candidate)) return;
    }
    // A panel link stays focused after it selects its group.
    if (panel.current?.contains(document.activeElement)) return;
    main.current.focus({ preventScroll: true });
  }, [pageKey, groupKey, navigation, historyTop, hasData]);

  // Give a pending scroll restore priority over card reveal in this commit.
  // Later Agents updates can change the selected card's group at the same URL.
  useLayoutEffect(() => {
    if (resizeTop !== undefined || restoringHistory) return;
    const link = detail && main.current.querySelector('.agent-open-area[aria-current="page"]');
    if (link) revealControl(link, chrome());
  }, [detail?.id, detail?.bind, !!currentRow, pageKey]);

  useLayoutEffect(() => {
    if (!resizePosition || !hasData) return;
    if (resizeTop !== undefined) {
      listScrollPort().scrollTo({ top: resizeTop, behavior: 'instant' });
      const { focusedCard } = resizePosition;
      if (focusedCard === document.activeElement && main.current.contains(focusedCard)) {
        revealControl(focusedCard, chrome());
      }
    }
    // This snapshot belongs to the tier transition, even if Agents now shows a different group.
    consumeResizePosition(resizePosition);
  }, [resizePosition, resizeTop, hasData]);

  useEffect(() => {
    if (!detail) document.title = waiting > 0 ? `(${waiting}) ${env.config.title}` : env.config.title;
  }, [waiting, !!detail]);

  async function sendKey(row, key) {
    const { target, binding: identity } = cards.get(row);
    if (!identity || bindings.get(identity) !== 1 || peerStatus.has(target.id)) return;
    if (key === 'esc') env.interrupted(target, agentsRequestId());
    setBusyKeys((b) => ({ ...b, [identity]: true }));
    const r = await env.api.post('/api/agent/keys', { agent: target, keys: [key] });
    setBusyKeys((b) => {
      const next = { ...b };
      delete next[identity];
      return next;
    });
    const response = r.data?.response;
    if (r.status === 409 || response?.outcome === 'target_changed') {
      if (isScopedPeer(target.id)) rejectPeer(target.id);
      env.toast('The agent changed or disappeared. The key was not sent. Refresh Agents and reopen the card before trying again.', FAILED);
    } else if (r.ok) env.toast(`${row.title || 'Agent'}: ${doneText(response, `${keyLabel(key)} sent.`)}`, toneOf(response));
    else if (r.status !== 401) env.toast(`Key not confirmed: ${describeError(r)} Check the screen before trying again.`, FAILED);
    refresh();
  }

  // pageWaiting indexes the rendered waiting cards. The Waiting filter keeps every
  // waiting card, so the indexes stay aligned; a filter that hides waiting cards
  // would have to map them another way.
  function waitingLink(agent) {
    return main.current.querySelectorAll(`${CARD_SELECTOR}.card-waiting > a.agent-open-area`)[pageWaiting.indexOf(agent)];
  }

  function revealWaiting(agent) {
    const link = waitingLink(agent);
    if (!link) return false;
    focusAndReveal(link, chrome());
    return true;
  }

  // A jump can land on a newer response: prefer its own row, then a unique identity.
  function matchWaiting(jump) {
    const matching = pageWaiting.filter((agent) => agent.identity === jump.identity);
    return matching.find((agent) => agent.row === jump.row) ?? (matching.length === 1 ? matching[0] : null);
  }

  // At 720 px and wider the detail is beside the list, so going to a waiting agent opens it.
  // Focus stays on its card, next to its quick keys, and Next can be pressed again.
  function openWaiting(agent) {
    const { href, scoped } = cards.get(agent.row);
    const rejected = peerStatus.has(scoped);
    previousJump.current = agent.identity;
    // A stored run of this agent is not the live agent.
    const target = cardDetail(agent.row, data.session);
    if (detail && agent.row === currentRow && detail.id === target.id && detail.bind === target.bind
      && (target.bind || detail.run === target.run) && !rejected) {
      revealWaiting(agent);
      // A card's Next can lead to the agent already on screen while others wait.
      if (waitingAgents.length === 1) env.toast('No other waiting agent to open.');
      return;
    }
    if (rejected) reopenPeer(scoped);
    // Reopening a rejected agent at its own URL adds no navigation to consume the jump.
    pendingJump.current = href === window.location.hash ? null : agent;
    listJump.current = { hash: href };
    if (agent.key === pageKey) revealWaiting(agent);
    env.pushHash(href);
  }

  function nextWaiting(card) {
    // Start after the agent being left: the card's own, the one opened on screen, or the
    // last one Next went to. One that no longer waits keeps its place in the order.
    const order = groups.flatMap((group) => (group === selected ? selectedRows : group.rows));
    const onScreen = wide ? currentRow : null;
    const jumped = order.filter((row) => previousJump.current !== null && identityOf(row) === previousJump.current);
    const last = jumped.length === 1 ? jumped[0] : null;
    const waits = (row) => waitingAgents.some((agent) => agent.row === row);
    const from = card ?? (detail && onScreen) ?? [onScreen, last].find(waits) ?? onScreen ?? last
      // Nothing was visited yet: start at the top of the group shown.
      ?? order[order.indexOf(selectedRows[0]) - 1];
    const agent = waitingAfter(order, waitingAgents, from);
    if (!agent) return;
    if (wide) {
      openWaiting(agent);
      return;
    }
    previousJump.current = agent.identity;
    if (agent.key === pageKey) revealWaiting(agent);
    else {
      pendingJump.current = agent;
      env.pushHash(groupHash(agent.key));
    }
  }

  function renderGroup(group) {
    const { key, session } = group;
    const rows = selectedRows;
    const occurrences = new Map();
    const shown = filter === 'waiting' ? rows.filter((row) => row.state === 'waiting') : rows;
    const label = html`<${GroupLabel} group=${group} marker=${markers.get(session)} />`;
    const filterButton = (value, text) => html`<button type="button" class="list-filter-button" id=${`list-filter-${value}`}
      aria-pressed=${String(filter === value)} onClick=${() => setCardFilter(value)}>${text}</button>`;
    // The element with class section-title stays the section's direct child, which
    // the sticky measurement and revealOffset select.
    return html`<section key=${key} class="agent-section" aria-labelledby="agent-group-title">
      ${desktop ? html`<div class="section-title section-title-bar">
        <h2 class="section-heading" id="agent-group-title">${label}</h2>
        <div role="group" class="list-filter" id="list-filter" aria-label="Show agents">
          ${filterButton('all', 'All')}${filterButton('waiting', 'Waiting')}
        </div>
      </div>` : html`<h2 class="section-title" id="agent-group-title">${label}</h2>`}
      ${filter === 'waiting' && !shown.length ? html`<p class="empty" id="list-filter-empty">No waiting agents in this group.</p>` : html`<ul class="agent-cards">
        ${shown.map((row) => {
          const { href, binding, scoped } = cards.get(row);
          const identity = bindings.get(binding) === 1 ? binding : null;
          const cardKey = JSON.stringify(identity
            ? [scoped || row.id, identity] : [row.id, scoped, href]);
          const occurrence = occurrences.get(cardKey) || 0;
          occurrences.set(cardKey, occurrence + 1);
          return html`<${AgentCard} key=${JSON.stringify([cardKey, occurrence])} row=${row} session=${session} href=${href}
            identity=${identity} current=${row === currentRow} desktop=${desktop} age=${ageOf(row)} finished=${finished(row)} unsent=${unsent.get(row)} env=${env} onKeys=${sendKey} busy=${!!busyKeys[identity] || peerStatus.has(scoped)}
            reopenRejected=${peerStatus.has(scoped) ? () => {
              // Unlike Next, opening the card itself moves the focus to the agent.
              listJump.current = null;
              reopenPeer(scoped);
            } : null}
            onNext=${href && row.state === 'waiting' && waitingAgents.length > 1 ? () => nextWaiting(row) : null} />`;
        })}
      </ul>`}
    </section>`;
  }

  const switchGroup = groups.length > (selected ? 1 : 0) ? () => setPicker(true) : null;
  const stale = state && ['offline', 'retrying', 'error'].includes(state.status);
  const pane = html`<div class=${cx('page list-page', singleSession && 'single-session')} data-list-group=${pageKey} data-list-filter=${filter}>
    ${showPanel ? html`<nav id="tab-groups-panel" class=${cx('group-panel', panelPinned && 'group-panel-pinned')}
      aria-labelledby="tab-groups-title" ref=${panel}>
      <h2 class="group-panel-title" id="tab-groups-title">Tab Groups</h2>
      <div class="group-panel-body">
        <${GroupLinks} groups=${groups} markers=${markers} pageKey=${pageKey} finished=${finished} landmark=${false} />
      </div>
    </nav>` : null}
    ${!desktop ? html`<header class="app-header" id="list-header" ref=${header}>
      <div class="header-row">
        <h1 class="header-title">Agents</h1>
        ${waitingAgents.length ? html`<button type="button" class="link-button need-count" id="list-next-waiting"
          title="Next waiting agent" aria-label=${`${waiting} need you. Next waiting agent`} onClick=${() => nextWaiting()}>${waiting} need you</button>`
          : waiting > 0 ? html`<span class="need-count">${waiting} need you</span>` : null}
        ${start ? html`<button type="button" class="icon-button" id="start-agent" aria-label="Start agent"
          title="Start agent" aria-haspopup="dialog" onClick=${start}>+</button>` : null}
        ${switchGroup ? html`<button type="button" class="icon-button" id="switch-group"
          aria-label="Switch group" title="Switch group" aria-haspopup="dialog" onClick=${switchGroup}>
          <svg aria-hidden="true" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round">
            <rect x="3" y="8" width="14" height="12" rx="2"/><path d="M7 4h12a2 2 0 0 1 2 2v10"/>
          </svg>
        </button>` : null}
        <button type="button" class="icon-button" id="list-refresh" aria-label="Refresh" title="Refresh" onClick=${() => refresh()}>
          <svg aria-hidden="true" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <path d="M20 4v6h-6M20 10a8 8 0 1 0 0 5"/>
          </svg>
        </button>
        <button type="button" class="icon-button" id="menu-button" aria-label="Menu" aria-haspopup="dialog"
          onClick=${() => { env.push.check(); setMenu(true); }}>⋯</button>
      </div>
    </header>` : null}
    ${env.notice ? html`<${Banner} id="banner-notice" tone="info" actions=${html`<button type="button" class="link-button" onClick=${env.clearNotice}>Dismiss</button>`}>${env.notice}<//>` : null}
    <main class=${cx('list-main', stale && 'is-stale')} id="main" aria-label="Agent list" tabindex="-1" ref=${main} ...${holdHandlers} onClickCapture=${settledKeys}>
      ${stale && state.error ? html`<${Banner} id="list-offline" tone="warn">${freshnessText(state, now)}<//>` : null}
      ${!data && !stale ? html`<${Loading} class="loading-area" label="Loading agents…" />` : null}
      ${data && !selected ? html`<p class="empty" id="list-empty">${groupKey === undefined ? 'No agents are running.' : 'No agents in this group.'}</p>` : null}
      ${launch ? html`<${LaunchWait} env=${env} launched=${launch} data=${data} bannerRef=${launchBanner}
        setWaiting=${setWaitingForLaunch} onDone=${endLaunch} />` : null}
      ${waitingElsewhere.length ? html`<${WaitingElsewhere} agents=${waitingElsewhere} session=${data.session}
        limit=${wide ? 4 : 3} onOpen=${wide ? openWaiting : null} onFollow=${({ row }) => {
          const { scoped } = cards.get(row);
          if (peerStatus.has(scoped)) reopenPeer(scoped);
        }} />` : null}
      ${selected ? renderGroup(selected) : null}
    </main>
    ${picker ? html`<${Sheet} id="sheet-groups" title="Switch group" onClose=${() => setPicker(false)} fallbackFocusRef=${main}>
      <${GroupLinks} groups=${groups} markers=${markers} pageKey=${pageKey} onPick=${() => setPicker(false)} />
    <//>` : null}
    <${ShellMenu} env=${env} current="agents" agentsHome=${!detail} desktop=${desktop}
      menu=${menu} setMenu=${setMenu} siri=${siri} setSiri=${setSiri} confirmAll=${confirmAll} setConfirmAll=${setConfirmAll} />
  </div>`;
  return html`<${Fragment}>
    ${desktop ? html`<${WorkbenchBar} env=${env} route=${route} state=${state} now=${now} stale=${stale}
      waiting=${waiting} nextWaiting=${waitingAgents.length ? () => nextWaiting() : null}
      start=${start} startActive=${startActive} refresh=${refresh} />` : null}
    ${pane}
  <//>`;
}
