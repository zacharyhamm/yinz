// Agents pages: one session-scoped tab group at a time.
import { describeError, freshnessText } from '../api.js';
import { html, useState, useEffect, useLayoutEffect, useRef, useNow, ServerHtml, RowBadges, paneTitle, stateLabel, QuickKeys, Banner, responseText, cx } from './ui.js';
import { Sheet, ConfirmSheet } from './sheets.js';
import { cardDetail, controlTarget, detailHash, groupHash, isScopedPeer, validGroupId } from '../app-route.js';
import { StartSheet, LaunchWait } from './manage.js';
import { SiriSetup } from './siri.js';
import { Notifications } from './notifications.js';
import { WorkbenchBar } from './topbar.js';
import { Fragment } from '../vendor/preact.module.js';

function nonblank(value) {
  return typeof value === 'string' && value.trim() !== '';
}

function normalizeLabel(name) {
  return name.trim().replace(/\s+/g, ' ');
}

export function groupAgents(agents) {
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

function GroupLabel({ group, marker, waiting = 0 }) {
  const { name, session, id, showId, rows } = group;
  return html`<span class="section-name">${name}</span>
    <span class="section-count">${` · ${rows.length} ${rows.length === 1 ? 'agent' : 'agents'}`}</span>
    ${waiting > 0 ? html`<span class="group-waiting"><span aria-hidden="true">! ${waiting}</span><span class="visually-hidden">, ${waiting} waiting</span></span>` : null}
    <span class="section-session">${session === null ? 'Owning session unknown'
      : html`${marker ? `${marker} · ` : ''}Session <span class=${marker ? 'section-session-spelling' : null}>${session}</span>${showId ? ` · Group ${id}` : ''}`}</span>`;
}

// The phone and split picker supplies its own navigation landmark. The desktop
// panel is already a labelled landmark, so its list is a plain container.
function GroupLinks({ groups, markers, pageKey, onPick, landmark = true, badges = false }) {
  const links = groups.map((group) => html`<a key=${group.key} class="button group-link" href=${groupHash(group.key)}
    aria-current=${group.key === pageKey ? 'page' : null} onClick=${onPick}>
    <${GroupLabel} group=${group} marker=${markers.get(group.session)} waiting=${badges ? groupWaiting(group) : 0} />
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
  return pane ? { top: listScrollPort().scrollTop, group: pane.dataset.listGroup } : null;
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

function restoreCardFocus(main, header, focus) {
  if (!focus || (document.activeElement !== document.body && document.activeElement !== focus.control)) return;
  let control;
  if (focus.identity) {
    const cards = [...main.querySelectorAll(CARD_SELECTOR)].filter((card) => card.dataset.agentRef === focus.identity);
    if (cards.length === 1) {
      const matches = [...cards[0].querySelectorAll(CARD_CONTROLS[focus.kind])]
        .filter((candidate) => candidate.dataset.key === focus.key && !candidate.matches(':disabled'));
      if (matches.length === 1) [control] = matches;
    }
  } else if (focus.href && main.contains(focus.control) &&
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

function AgentCard({ row, session, href, identity, current, env, onKeys, onNext, busy, reopenRejected }) {
  const waiting = row.state === 'waiting';
  const onOpen = reopenRejected && ((event) => {
    if (event.button === 0 && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey) reopenRejected();
  });
  const content = html`<${ServerHtml} html=${row.html} class="card-html" />
    <${RowBadges} row=${row} peerSession=${session ?? 'unavailable'} />
    ${!href ? html`<span class="hint">${nonblank(row.prompt_unavailable) ? row.prompt_unavailable
      : 'Live controls are unavailable. Refresh Agents to try again.'}</span>` : null}`;
  return html`<li class=${cx('agent-card', `card-${row.state || 'unknown'}`, row.wait_needs_a_person && 'card-needs-person')} data-agent-id=${row.id} data-agent-ref=${identity}>
    ${href ? html`<a class="card-main agent-open-area" href=${href} onClick=${onOpen} aria-current=${current ? 'page' : null} aria-label=${`Open ${paneTitle(row, row.title || row.id)}, ${stateLabel(row.state)}`}>${content}</a>`
      : html`<div class="card-main">${content}</div>`}
    ${onNext ? html`<button type="button" class="link-button card-waiting-next"
      onClick=${onNext}>Next waiting agent</button>` : null}
    ${waiting ? html`<div class="card-actions">
      <${QuickKeys} keys=${cardKeys(env.config)} disabled=${busy || !identity} label=${`Quick keys for ${row.title || 'agent'}`}
        onKey=${(k) => onKeys(row, k)} />
      ${href ? html`<a class="button agent-open" href=${href} onClick=${onOpen}>Open</a>` : null}
    </div>` : null}
  </li>`;
}

export function ListView({ env, state, refresh, agentsRequestId, setWaitingForLaunch, agents, groups, selected, currentRow, route, entry, desktop, resizePosition, consumeResizePosition, peerStatus, rejectPeer, reopenPeer }) {
  const { groupKey, navigation } = route;
  const detail = route.view === 'detail' ? route : null;
  const now = useNow(1000);
  const [siri, setSiri] = useState(false);
  const [menu, setMenu] = useState(false);
  const [picker, setPicker] = useState(false);
  const [confirmAll, setConfirmAll] = useState(false);
  // In memory only, and only on desktop. Global counts and Next waiting ignore it.
  const [cardFilter, setCardFilter] = useState('all');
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
  const [launcher, setLauncher] = useState(null);
  const launch = launcher?.entry === entry ? launcher?.launch : null;
  useLayoutEffect(() => setLauncher(null), [entry]);
  const data = state?.data;
  const hasData = !!data;
  const waiting = data && data.counts && Number.isInteger(data.counts.waiting) ? data.counts.waiting : agents.filter((a) => a.state === 'waiting').length;
  const markers = sessionMarkers(groups);
  const pageKey = groupKey ?? selected?.key;
  const resizeTop = resizePosition?.group === pageKey ? resizePosition?.top : undefined;
  const historyTop = navigation?.position?.group === pageKey ? navigation?.position?.top : undefined;
  const cards = new Map();
  const bindings = new Map();
  for (const row of agents) {
    const route = cardDetail(row, data.session);
    const href = route && detailHash(route);
    const target = controlTarget(row, data.session);
    const binding = target ? JSON.stringify(target) : null;
    if (binding) bindings.set(binding, (bindings.get(binding) || 0) + 1);
    cards.set(row, { href, target, binding, scoped: route?.bind && isScopedPeer(route.id) ? route.id : null });
  }
  const waitingAgents = groups.flatMap((group) => group.rows
    .filter((row) => row.state === 'waiting' && cards.get(row).href)
    .map((row) => {
      const { binding, href } = cards.get(row);
      return { row, key: group.key, identity: bindings.get(binding) === 1 ? binding : href };
    }));
  const pageWaiting = waitingAgents.filter((agent) => agent.key === pageKey);
  const header = useRef(null);
  const panel = useRef(null);
  const pinned = useRef(false);
  const main = useRef(null);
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
    if (launch) focusAndReveal(launchBanner.current, chrome());
  }, [launch]);
  const previousJump = useRef(null);
  const pendingJump = useRef(null);
  const previousPage = useRef(pageKey);
  const handledNavigation = useRef(null);
  const restoringHistory = historyTop !== undefined && handledNavigation.current !== navigation;
  const previousData = useRef(null);
  // Capture focus before reconciliation, while the old cards and group links still exist.
  const dataChanged = data && data !== previousData.current;
  const cardFocus = dataChanged && pageKey === previousPage.current && main.current
    ? captureCardFocus(main.current, chrome())
    : null;
  const pickerSheet = dataChanged && picker ? document.getElementById('sheet-groups') : null;
  // The open picker owns the group links; otherwise the desktop panel does.
  const groupBody = pickerSheet ? pickerSheet.querySelector('.sheet-body')
    : dataChanged ? panel.current?.querySelector('.group-panel-body') : null;
  const focusedGroup = groupBody?.querySelector('.group-link:focus');
  const groupHref = focusedGroup?.getAttribute('href');
  const groupLinkWasVisible = focusedGroup && hiddenGroupLinkOffset(focusedGroup, groupBody) === 0;

  useLayoutEffect(() => {
    previousData.current = data;
    restoreCardFocus(main.current, chrome(), cardFocus);
    // A card the Waiting filter now hides cannot keep focus. Keep it in the list.
    if (cardFocus && filter === 'waiting' && document.activeElement === document.body) {
      main.current.focus({ preventScroll: true });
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
  }, [data, pageKey]);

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
    if (detail || groupKey === undefined) return;
    if (pageKey === previous || picker || menu || confirmAll) return;
    if (pushed && jump?.key === pageKey) {
      const matching = pageWaiting.filter((agent) => agent.identity === jump.identity);
      const exactRow = matching.find((agent) => agent.row === jump.row);
      const candidate = exactRow ?? (matching.length === 1 ? matching[0] : null);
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
      env.toast('The agent changed or disappeared. The key was not sent. Refresh Agents and reopen the card before trying again.');
    } else if (r.ok) env.toast(`${row.title || 'Agent'}: ${responseText(response)}`);
    else if (r.status !== 401) env.toast(`Key not confirmed: ${describeError(r)} Check the screen before trying again.`);
    refresh();
  }

  // pageWaiting indexes the rendered waiting cards. The Waiting filter keeps every
  // waiting card, so the indexes stay aligned; a filter that hides waiting cards
  // would have to map them another way.
  function revealWaiting(agent) {
    const links = main.current.querySelectorAll(`${CARD_SELECTOR}.card-waiting > a.agent-open-area`);
    const link = links[pageWaiting.indexOf(agent)];
    if (!link) return false;
    focusAndReveal(link, chrome());
    return true;
  }

  function nextWaiting(fromRow) {
    const matches = fromRow ? (agent) => agent.row === fromRow
      : (agent) => agent.identity === previousJump.current;
    const previous = waitingAgents.findIndex(matches);
    const ambiguous = !fromRow && previous !== waitingAgents.findLastIndex(matches);
    const index = ambiguous ? 0 : (previous + 1) % waitingAgents.length;
    const agent = waitingAgents[index];
    if (!agent) return;
    previousJump.current = agent.identity;
    if (agent.key === pageKey) revealWaiting(agent);
    else {
      pendingJump.current = agent;
      env.pushHash(groupHash(agent.key));
    }
  }

  function renderGroup(group) {
    const { key, session, rows } = group;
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
            identity=${identity} current=${row === currentRow} env=${env} onKeys=${sendKey} busy=${!!busyKeys[identity] || peerStatus.has(scoped)}
            reopenRejected=${peerStatus.has(scoped) ? () => reopenPeer(scoped) : null}
            onNext=${href && row.state === 'waiting' && waitingAgents.length > 1 ? () => nextWaiting(row) : null} />`;
        })}
      </ul>`}
    </section>`;
  }

  const start = !launch ? () => setLauncher({ entry, groupKey: pageKey }) : null;
  const switchGroup = groups.length > (selected ? 1 : 0) ? () => setPicker(true) : null;
  const stale = state && ['offline', 'retrying', 'error'].includes(state.status);
  const pane = html`<div class="page list-page" data-list-group=${pageKey}>
    ${showPanel ? html`<nav id="tab-groups-panel" class=${cx('group-panel', panelPinned && 'group-panel-pinned')}
      aria-labelledby="tab-groups-title" ref=${panel}>
      <h2 class="group-panel-title" id="tab-groups-title">Tab Groups</h2>
      <div class="group-panel-body">
        <${GroupLinks} groups=${groups} markers=${markers} pageKey=${pageKey} landmark=${false} badges=${true} />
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
    <main class=${cx('list-main', stale && 'is-stale')} id="main" aria-label="Agent list" tabindex="-1" ref=${main}>
      ${stale && state.error ? html`<${Banner} id="list-offline" tone="warn">${freshnessText(state, now)}<//>` : null}
      ${!data && (!state || state.loading) ? html`<p class="empty">Loading agents…</p>` : null}
      ${data && !selected ? html`<p class="empty" id="list-empty">${groupKey === undefined ? 'No agents are running.' : 'No agents in this group.'}</p>` : null}
      ${launch ? html`<${LaunchWait} env=${env} launched=${launch} data=${data} bannerRef=${launchBanner}
        setWaiting=${setWaitingForLaunch} onDone=${() => setLauncher(null)} />` : null}
      ${selected ? renderGroup(selected) : null}
    </main>
    ${launcher && launcher.entry === entry && !launch ? html`<${StartSheet} key=${launcher.activeGroup} env=${env} groupKey=${launcher.groupKey} fallbackFocusRef=${main} onClose=${() => setLauncher(null)}
      onUseActiveGroup=${(closedGroup) => {
        setLauncher({ entry, activeGroup: true });
        if (groupKey === JSON.stringify([data?.session, closedGroup])) {
          const beforeRefresh = agentsRequestId();
          refresh({ afterInflight: true });
          env.replaceHash('#/', { homeAfter: beforeRefresh });
        }
      }}
      onLaunched=${(launch) => { setLauncher({ entry, launch }); refresh(); }} />` : null}
    ${picker ? html`<${Sheet} id="sheet-groups" title="Switch group" onClose=${() => setPicker(false)} fallbackFocusRef=${main}>
      <${GroupLinks} groups=${groups} markers=${markers} pageKey=${pageKey} onPick=${() => setPicker(false)} />
    <//>` : null}
    ${!desktop && menu ? html`<${Sheet} id="sheet-menu" title="Menu" onClose=${() => setMenu(false)}>
      <div class="menu-list">
        <button type="button" class="button menu-item" onClick=${() => { setMenu(false); setSiri(true); }}>Add to Siri</button>
        <${Notifications} push=${env.push} />
        ${!env.logoutProgress ? html`
          <button type="button" class="button menu-item" id="logout" onClick=${() => { setMenu(false); env.logout(false); }}>Log out</button>
          <button type="button" class="button menu-item" id="logout-all" onClick=${() => { setMenu(false); setConfirmAll(true); }}>Log out everywhere</button>
        ` : null}
      </div>
    <//>` : null}
    ${!desktop && siri ? html`<${SiriSetup} operation=${env.siri} onClose=${() => setSiri(false)} />` : null}
    ${!desktop && confirmAll ? html`<${ConfirmSheet} id="sheet-logout-all" title="Log out everywhere?" danger=${true}
      message="Every signed-in device, including this one, will need the password again."
      confirmLabel="Log out everywhere" confirmId="logout-all-confirm" onClose=${() => setConfirmAll(false)} onConfirm=${() => env.logout(true)} />` : null}
  </div>`;
  return html`<${Fragment}>
    ${desktop ? html`<${WorkbenchBar} env=${env} route=${route} state=${state} now=${now} stale=${stale}
      waiting=${waiting} nextWaiting=${waitingAgents.length ? () => nextWaiting() : null}
      start=${start} refresh=${refresh} />` : null}
    ${pane}
  <//>`;
}
