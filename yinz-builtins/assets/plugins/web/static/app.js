// Entry point for `/`: bootstrap config, credentials, session check and routing.
import {
  KEYS, readBootstrapConfig, refreshedSections, safeStorage, createTokenStore, createApi, describeError,
  saveReturn, setNotice, takeNotice, logoutNotice, createPoller,
} from './api.js';
import { createSubmissions, outcomeNotice, sameTarget } from './submission.js';
import { agentCardItems, cardDetail, controlTarget, detailCardRow, detailHash, peerRow, parseHash, entryState, groupHash, resumeHash, validSectionPath, viewHash } from './app-route.js';
import { html, render, useState, useEffect, useLayoutEffect, useMemo, useRef, useCallback, useNow, usePoller, usePressed, PluginActionScope, Loading, paneTitle, cx, FAILED } from './views/ui.js';
import { finishKey, groupAgents, isFinished, trackFinished, visibleListCardControl, visibleListPosition, waitingAfter, ListView } from './views/list.js';
import { DetailView } from './views/detail.js';
import { Inspector } from './views/inspector.js';
import { StartSheet, takeLeftStart, useSubmitLock } from './views/manage.js';
import { SectionPage, visibleSectionPosition } from './views/section.js';
import { useNotifications } from './views/notifications.js';
import { useSiriOperation } from './views/siri.js';
import { TimelineCache } from './timeline.js';

const config = readBootstrapConfig(document);
const initialSections = config.sections;
const local = safeStorage(() => window.localStorage);
const session = safeStorage(() => window.sessionStorage);
const tokens = createTokenStore({ local, session });
const timelines = new TimelineCache();
let leaving = false;
let loggingOut = false;

/** Keep the route (drafts are already persisted) and go to /login. */
function toLogin(notice) {
  if (leaving) return;
  leaving = true;
  timelines.clear();
  saveReturn(session, window.location.hash);
  if (notice) setNotice(session, notice);
  // Let in-flight continuations persist their state before navigating.
  window.setTimeout(() => window.location.assign('/login'), 0);
}

const api = createApi({
  fetch: (url, init) => window.fetch(url, init),
  tokens,
  config,
  onUnauthenticated: () => {
    if (!loggingOut) toLogin('Your sign-in expired or was revoked. Sign in again.');
  },
});

const visibilityListeners = new Set();
document.addEventListener('visibilitychange', () => {
  for (const listener of visibilityListeners) listener();
});
const visibility = {
  isHidden: () => document.hidden,
  subscribe(listener) {
    visibilityListeners.add(listener);
    return () => visibilityListeners.delete(listener);
  },
};

// Another tab logged out: leave without touching pending submission records.
window.addEventListener('storage', (event) => {
  if (event.key !== KEYS.token && event.key !== null) return;
  if (!tokens.get() && !loggingOut) {
    api.bumpAuthGeneration();
    toLogin('You were signed out in another tab.');
  }
});

const submissions = createSubmissions({ storage: session, api });
// Keep the offsets per history entry so revisiting a group can have its own
// position. A section entry keeps its section's offset ({ section, top }).
const listScroll = new Map();
const visiblePosition = () => visibleSectionPosition() ?? visibleListPosition();
// A section offset belongs to a section page; the list reads only group offsets.
function entryPosition(entry, route) {
  const saved = listScroll.get(entry);
  return saved?.section === undefined || route.view === 'section' ? saved : undefined;
}
// The agent whose prompt box is on screen, and the last name of each one. A title can be
// a whole first prompt, which would bury what a message says about the agent.
let openAgent = null;
const agentNames = new Map();
const NAME_LENGTH = 60;
// Which agents have finished (see trackFinished) and when the user interrupted one. A
// section page replaces the Agents pages, which find both here when they return.
let seenAgents = null;
const interruptions = new Map();
const documentId = crypto.getRandomValues(new Uint32Array(4)).join('-');
let lastEntry = null;
let lastHash = window.location.hash;
function markEntry() {
  const next = entryState(window.history.state, lastEntry);
  lastEntry = next.lastIndex;
  if (!next.changed) return false;
  // A new entry after Back can reuse the index of a discarded Forward entry.
  listScroll.delete(lastEntry);
  try {
    window.history.replaceState(next.state, '', window.location.href);
  } catch {
    // Without the marker the back button falls back to replacing the entry.
  }
  return true;
}
markEntry();

const TOAST_MS = 6000;
// A failure usually asks for a check or a retry, so it stays long enough to act on.
const ERROR_TOAST_MS = 15000;

const wideLayout = window.matchMedia('(min-width: 720px)');
const desktopLayout = window.matchMedia('(min-width: 1100px)');
const currentTier = () => desktopLayout.matches ? 'desktop' : wideLayout.matches ? 'split' : 'phone';
// The Right Inspector column opens by default only where the center stays roomy.
// This is a band within the desktop tier, not a tier: list scroll and focus
// restoration follow tier changes only.
const roomyLayout = window.matchMedia('(min-width: 1280px)');
const tiers = {
  current: currentTier,
  subscribe(listener) {
    wideLayout.addEventListener('change', listener);
    desktopLayout.addEventListener('change', listener);
    return () => {
      wideLayout.removeEventListener('change', listener);
      desktopLayout.removeEventListener('change', listener);
    };
  },
};
const sectionById = (id) => config.sections.find((section) => section.id === id);

// Promoting a preview to its detail URL keeps the mounted controls. A change
// of run keeps the controls only when the mounted store has already retargeted.
function useDetailVisit(detail, entry, implicit, rejected) {
  const last = useRef(null);
  const sequence = useRef(0);
  if (!detail) {
    last.current = null;
    return null;
  }
  const previous = last.current;
  const sameAgent = previous && detail.id === previous.detail.id && detail.bind === previous.detail.bind;
  const run = detail.run || '';
  // A history response can move the store before the implicit card catches up.
  const samePreview = implicit && sameAgent && previous.entry === entry && previous.detail.run === detail.run;
  // A list update can add or remove a preview's run while the peer is rejected.
  const keepRejection = sameAgent && rejected && (implicit || entry === previous.entry);
  const keep = sameAgent && (keepRejection || samePreview || previous.visit.run === run);
  const visit = keep ? previous.visit : { key: ++sequence.current, run };
  // Adding or removing a run replaces the store even on a rejected peer visit.
  if (keep && !!detail.run !== !!previous.detail.run) visit.run = run;
  last.current = { visit, detail, entry };
  return {
    key: visit.key,
    retarget: (nextRun) => { visit.run = nextRun; },
    reopen: () => { last.current = null; },
  };
}

/** The desktop center while no agent is open: the agents are loading, failed or absent. */
function EmptyCenter({ state, loaded, group, refresh }) {
  const [retrying, retry] = usePressed(refresh);
  const failed = !loaded && ['offline', 'retrying', 'error'].includes(state?.status);
  const now = useNow();
  // The server can ask for a pause, which a manual retry respects too.
  const wait = failed && state.retryAfterAt ? Math.max(0, Math.ceil((state.retryAfterAt - now) / 1000)) : 0;
  // The list beside it says the same, and is the one that is announced.
  return html`<div class="empty-center" id="empty-center" aria-hidden=${!loaded && !failed ? 'true' : null}>
    ${failed ? html`<p>Could not load the agents. Yinz ${wait > 0 ? `tries again in ${wait} s` : 'keeps trying'}.</p>
        <button type="button" class="button" id="empty-center-retry" aria-disabled=${wait > 0 ? 'true' : null}
          aria-busy=${retrying ? 'true' : null} onClick=${wait > 0 ? null : retry}>Retry now</button>`
      : !loaded ? html`<${Loading} label="Loading agents…" />`
      : group ? html`<p>The agents in this group cannot be opened here.</p>`
      : html`<p>No agent is open. Choose + Start agent above to start one.</p>`}
  </div>`;
}

function AgentPages({ route, env }) {
  const { entry } = route;
  const [{ tier, position }, setLayout] = useState(() => ({ tier: currentTier() }));
  const pendingFocus = useRef(null);
  const visibleCard = useRef(null);
  const wide = tier !== 'phone';
  const desktop = tier === 'desktop';
  const [roomy, setRoomy] = useState(() => roomyLayout.matches);
  useLayoutEffect(() => {
    const change = () => setRoomy(roomyLayout.matches);
    roomyLayout.addEventListener('change', change);
    change();
    return () => roomyLayout.removeEventListener('change', change);
  }, []);
  const band = desktop && roomy ? 'roomy' : tier;
  // A section unmounts AgentPages. Hand its origin to the first detail only,
  // after the list has selected a preview for a group entry.
  const returningCard = route.navigation?.from === 'section' ? route.navigation.position?.card : null;
  const returning = useRef(returningCard?.detail ? returningCard : null);
  const origin = returning.current === returningCard ? returning.current : null;
  // The inspector's open state outlives the keyed DetailView. It belongs to the
  // band it was set in; any other band shows that band's default.
  const [inspector, setInspector] = useState(() => ({
    band: wide && origin ? band : null, open: origin?.timeline ? origin.inspectorOpen : !!origin, focus: false,
  }));
  // Only a plugin tab can follow selection across keyed detail visits.
  const pluginTab = useRef(null);
  const inspectorBand = useRef(band);
  inspectorBand.current = band;
  const ownInspector = inspector.band === band;
  const inspectorOpen = ownInspector ? inspector.open : band === 'roomy';
  const setInspectorOpen = useCallback((open, { focus = false } = {}) => {
    setInspector({ band: inspectorBand.current, open, focus });
  }, []);
  const consumeInspectorFocus = useCallback(() => {
    setInspector((value) => value.focus ? { ...value, focus: false } : value);
  }, []);
  // Any breakpoint change resets to the new band's default, even on a return to
  // the band a choice was made in.
  useLayoutEffect(() => {
    setInspector((value) => value.band === null || value.band === band ? value : { band: null, open: false, focus: false });
  }, [band]);
  function consumeResizePosition(restored) {
    setLayout((layout) => layout.position === restored ? { tier: layout.tier, position: null } : layout);
  }
  const explicit = route.view === 'detail';
  const showList = wide || !explicit;
  function rememberVisibleCard() {
    // Media change handlers can see the new viewport size before the tier commits.
    if (currentTier() === tier) visibleCard.current = visibleListCardControl();
  }
  useLayoutEffect(() => {
    const focus = pendingFocus.current;
    pendingFocus.current = null;
    if (focus && document.activeElement === document.body) {
      const previous = document.getElementById(focus.id);
      // Desktop has no Switch group command. Its Tab Groups panel takes the focus.
      const panelLink = focus.id === 'switch-group'
        ? document.querySelector('#tab-groups-panel .group-link[aria-current="page"]') : null;
      const target = previous ?? panelLink ?? document.querySelector(showList ? '.list-main' : '.detail-page');
      target?.focus({ preventScroll: true });
    }
    const resize = () => {
      const next = currentTier();
      if (next === tier) return;
      // The committed layout still owns the outgoing scrollport.
      const outgoing = visibleListPosition();
      if (outgoing) listScroll.set(entry, outgoing);
      const active = document.activeElement;
      const hideList = explicit && next === 'phone';
      // StartSheet itself restores focus inside its Start task across the tier change.
      if (active?.closest('#inspector-toggle, #detail-inspector') && !active.closest('#task-start')) {
        pendingFocus.current = { id: 'inspector-toggle' };
      } else if (active?.closest('#detail-back, #workbench-bar, #list-header, #tab-groups-panel, #list-filter, #waiting-elsewhere, #sheet-menu, #sheet-siri, #sheet-logout-all')
        || (hideList && active?.closest('.list-page'))) {
        pendingFocus.current = { id: active.id };
      }
      const saved = listScroll.get(entry);
      const focusedCard = outgoing && !hideList && active === visibleCard.current ? visibleCard.current : null;
      setLayout({ tier: next, position: saved ? { ...saved, route, focusedCard } : null });
    };
    document.addEventListener('focusin', rememberVisibleCard);
    document.addEventListener('scroll', rememberVisibleCard, true);
    window.addEventListener('resize', rememberVisibleCard);
    const viewport = window.visualViewport;
    viewport?.addEventListener('scroll', rememberVisibleCard);
    viewport?.addEventListener('resize', rememberVisibleCard);
    wideLayout.addEventListener('change', resize);
    desktopLayout.addEventListener('change', resize);
    resize();
    return () => {
      document.removeEventListener('focusin', rememberVisibleCard);
      document.removeEventListener('scroll', rememberVisibleCard, true);
      window.removeEventListener('resize', rememberVisibleCard);
      viewport?.removeEventListener('scroll', rememberVisibleCard);
      viewport?.removeEventListener('resize', rememberVisibleCard);
      wideLayout.removeEventListener('change', resize);
      desktopLayout.removeEventListener('change', resize);
    };
  }, [tier, route, entry, showList]);
  // Agents updates can move the card with no change in focus or scroll offset.
  useLayoutEffect(rememberVisibleCard);

  const [listWait, setListWait] = useState(false);
  const [detailWait, setDetailWait] = useState(false);
  // { entry, after }: the phone detail in this entry needs the other waiting agents,
  // from a read later than `after`.
  const [triage, setTriage] = useState(null);
  const triaging = triage?.entry === entry;
  // Phone Details shares the list's mapped fields even when the list isn't mounted.
  const needsCards = route.bind && route.tab === 'details' && env.config.sections.length > 0;
  const [state, refresh, agentsRequestId] = usePoller({
    key: 'agents', paused: !showList && !listWait && !detailWait && !triaging && !needsCards && !(route.bind && !route.run),
    freshOnResume: env.config.sections.length > 0,
    intervalMs: listWait === 'fast' || detailWait === 'fast' ? Math.min(1000, env.config.poll.list_ms) : env.config.poll.list_ms,
    env,
    run: async ({ signal }) => {
      const r = await env.api.get('/api/agents', { signal });
      return r.ok && !Array.isArray(r.data?.agents) ? { ok: false, kind: 'malformed' } : r;
    },
  });
  // Returning to the list after a closure needs a read started after that closure.
  const waitingForHomeRead = route.homeAfter !== undefined && !(state?.dataRequestId > route.homeAfter);
  const listState = waitingForHomeRead && state ? { ...state, data: undefined } : state;
  const data = listState?.data;
  const sections = useMemo(() => refreshedSections(data?.plugin_sections, config.sections), [data]);
  // Route parsing outside AgentPages needs the same directory as the cards.
  useLayoutEffect(() => { config.sections = sections; }, [sections]);
  env = { ...env, config: { ...config, sections } };
  const agents = useMemo(() => data ? data.agents.filter((a) => a && typeof a.id === 'string') : [], [data]);
  const [seen, setSeen] = useState(seenAgents);
  const groups = useMemo(() => groupAgents(agents, seen), [agents, seen]);
  const session = data?.session;
  const cardsReady = data && listState.status === 'ok' && !listState.paused && listState.dataRequestId > listState.pausedRequestId;
  const cardItems = useMemo(() => cardsReady ? agents.flatMap(row =>
    agentCardItems(row.plugin_cards, env.config.sections, controlTarget(row, session))) : null,
    [cardsReady, agents, session, env.config.sections]);
  const waiting = Number.isInteger(data?.counts?.waiting) ? data.counts.waiting : agents.filter((a) => a.state === 'waiting').length;
  // The detail URL Next is opening beside the list ({ hash }), then the entry it opened
  // ({ entry }). Focus stays on that agent's card, so DetailView does not take it, even
  // if a run recorded later remounts it. Child effects run before this one clears it.
  const listJump = useRef(null);
  useLayoutEffect(() => {
    if (listJump.current?.entry !== entry) listJump.current = null;
  }, [entry]);
  const previousGroup = useRef(null);
  const preview = useRef(null);
  let currentRow = explicit ? detailCardRow(agents, route, session) : null;
  const detailGroupKey = explicit ? groups.find((group) => group.rows.includes(currentRow))?.key : undefined;
  let groupKey = route.groupKey;
  let detail = explicit ? route : null;
  if (wide && explicit) {
    groupKey = detailGroupKey
      ?? groups.find((group) => group.key === previousGroup.current)?.key;
  }
  const selected = groupKey == null
    ? groups.find((group) => group.key === route.preferredGroupKey)
      ?? groups.find((group) => group.session === session && group.id === 0)
      ?? groups[0]
    : groups.find((group) => group.key === groupKey);
  if (showList && selected) previousGroup.current = selected.key;

  // Start agent belongs to AgentPages: at 1100 px and wider its task panel needs
  // the inspector column even when no detail is shown. `launcher` is an open
  // Start form ({ id, entry, activeGroup, groupKey, attempted, attemptedError }) or a launch wait
  // ({ id, entry, launch }). A form below 1100 px is entry-scoped, as its modal
  // sheet always was; at desktop it belongs to the workbench and carries across
  // navigation. A launch wait stays entry-scoped everywhere.
  const [launcher, setLauncher] = useState(null);
  const launcherRef = useRef(launcher);
  launcherRef.current = launcher;
  const tierRef = useRef(tier);
  tierRef.current = tier;
  const startSeq = useRef(0);
  const startLock = useSubmitLock();
  const [detailBusy, setDetailBusy] = useState(false);
  const [startClaim, setStartClaim] = useState(0);
  const anyBusy = startLock.busy || detailBusy;
  // The group shown in the list. A desktop Start launches into the group shown
  // when it is submitted; below 1100 px the modal sheet pins the opening group.
  const livePageKey = route.groupKey ?? selected?.key;
  const livePageKeyRef = useRef(livePageKey);
  livePageKeyRef.current = livePageKey;
  useLayoutEffect(() => {
    setLauncher((value) => {
      if (!value || value.entry === entry) return value;
      if (value.launch || tierRef.current !== 'desktop') return null;
      return { ...value, entry };
    });
  }, [entry]);
  // Leaving desktop pins the group the list shows now.
  useLayoutEffect(() => {
    if (!desktop) setLauncher((value) => value && !value.launch ? { ...value, groupKey: livePageKeyRef.current } : value);
  }, [desktop]);
  const startForm = launcher && !launcher.launch && showList && (desktop || launcher.entry === entry) ? launcher : null;
  const startPanel = desktop && !!startForm;
  const startPanelRef = useRef(startPanel);
  startPanelRef.current = startPanel;
  const startTask = startForm ? startForm.id : null;
  // Each Start task starts without an earlier attempt's error or lock: a reply
  // for an ended task is fenced out, as it was when each sheet had its own form.
  useLayoutEffect(() => startLock.reset({ release: true }), [startTask]);
  const endStart = useCallback(() => setLauncher((value) => value && !value.launch ? null : value), []);
  const dropAttemptedError = useCallback(() => setLauncher((value) =>
    value?.attemptedError ? { ...value, attemptedError: undefined } : value), []);

  useLayoutEffect(() => {
    if (explicit || route.groupKey !== undefined || waitingForHomeRead) return;
    if (window.history.state?.yinzIndex !== entry || window.location.hash !== route.hash) return;
    if (route.resume) {
      if (!data) return;
      const hash = resumeHash(route.resume, agents, session, groups);
      env.replaceHash(hash || (selected ? groupHash(selected.key) : '#/'));
      return;
    }
    if (selected) env.replaceHash(groupHash(selected.key));
    else if (route.homeAfter !== undefined) env.replaceHash('#/');
  }, [route, waitingForHomeRead, selected, data]);

  if (wide && !explicit && selected && !route.resume) {
    const previous = preview.current?.group === selected.key ? preview.current.route : null;
    const candidates = selected.rows.map((row) => ({ row, route: cardDetail(row, session, env.agentTabs) })).filter((item) => item.route);
    const kept = previous && candidates.find(({ route }) => route.id === previous.id && route.bind === previous.bind
      && (route.bind || route.run === previous.run));
    const restored = origin && candidates.find(({ row }) =>
      (row.run ?? null) === origin.detail.run && sameTarget(controlTarget(row, session), origin.detail.target));
    const card = restored ?? kept ?? candidates[0];
    if (card) {
      currentRow = card.row;
      detail = restored ? { ...card.route, tab: origin.detail.tab }
        : kept ? { ...card.route, tab: previous.tab } : card.route;
    }
  }
  preview.current = !explicit && detail ? { group: selected.key, route: detail } : null;
  useLayoutEffect(() => {
    if (detail || data || !origin) returning.current = null;
  });

  // A scoped selector identifies the same peer in list and history responses.
  const [peerStatus, setPeerStatus] = useState(() => new Map());
  function rejectPeer(id) {
    setPeerStatus((previous) => new Map(previous).set(id, 'rejected'));
  }
  const status = detail?.bind && peerStatus.get(detail.id);
  const visit = useDetailVisit(detail, entry, !explicit, status === 'rejected');
  function reopenPeer(id) {
    if (detail?.id === id) visit.reopen();
    setPeerStatus((previous) => new Map(previous).set(id, 'verifying'));
  }
  function verifiedPeer(id) {
    setPeerStatus((previous) => {
      if (previous.get(id) !== 'verifying') return previous;
      const next = new Map(previous);
      next.delete(id);
      return next;
    });
  }
  useLayoutEffect(() => {
    openAgent = detail?.bind ? detail.id : null;
  }, [detail?.id, detail?.bind]);
  useLayoutEffect(() => () => { openAgent = null; }, []);
  useLayoutEffect(() => {
    for (const row of agents) {
      const target = controlTarget(row, session);
      if (target) env.named(target.id, row);
    }
  }, [agents]);
  const [hidden, setHidden] = useState(env.visibility.isHidden);
  useLayoutEffect(() => env.visibility.subscribe(() => setHidden(env.visibility.isHidden())), []);
  // Before paint, so an agent that finished never shows Idle first.
  useLayoutEffect(() => {
    if (!data) return;
    seenAgents = trackFinished(seenAgents, agents, {
      open: hidden ? null : currentRow, interruptions,
      updatedAt: listState.updatedAt, dataRequestId: listState.dataRequestId,
    });
    setSeen(seenAgents);
  }, [agents, currentRow, hidden, listState?.dataRequestId]);
  // An implicit preview picks the first openable card, even for duplicate public IDs.
  const storedRow = detail && !detail.bind && (explicit ? currentRow : detailCardRow(agents, detail, session));
  const storedSource = storedRow && peerRow(storedRow, session) && detail.id === storedRow.id
    ? { id: storedRow.id, run: storedRow.run, storedPeer: true } : null;
  // A tab=details entry shows Timeline in the center and opens the inspector to
  // Info, without moving focus. A user close sticks until another entry, agent
  // or band; a retarget replacing this entry's run keeps it closed.
  const detailsEntry = wide && detail?.tab === 'details';
  useLayoutEffect(() => {
    if (detailsEntry) setInspector({ band, open: true, focus: false });
  }, [band, entry, detail?.id, detail?.bind, detailsEntry]);
  // One inspector task at a time. Opening Start ends an idle Move or Close
  // (startClaim); DetailView's tasks and tabs claim the column from an idle
  // Start. A busy task in either owner keeps the other openers disabled.
  const claimInspector = () => {
    if (startLock.locked()) return false;
    endStart();
    return true;
  };
  const setDetailInspectorOpen = (open, options) => {
    if (!open && startPanelRef.current) {
      if (startLock.locked()) return;
      endStart();
    }
    setInspectorOpen(open, options);
  };
  const focusStartTask = () => {
    const region = document.querySelector('#task-start, #sheet-start');
    (region?.querySelector('button:not([disabled]), input:not([disabled]), select:not([disabled])') ?? region)?.focus({ preventScroll: true });
  };
  const launchWait = launcher?.launch && launcher.entry === entry ? launcher.launch : null;
  // A launch that is ready to open no longer waits, so another can start.
  const start = (!launchWait || !listWait) && !anyBusy ? () => {
    if (startForm) {
      focusStartTask();
      return;
    }
    // Keep a delayed first Agents read from navigating away from this form.
    if (route.resume) env.replaceHash('#/');
    setLauncher({ id: ++startSeq.current, entry, activeGroup: false, groupKey: livePageKey, ...takeLeftStart(env) });
    if (desktop) {
      setInspectorOpen(true);
      setStartClaim((n) => n + 1);
    }
  } : null;
  // Reopen a rejected Start launch, found on an agent page, in the Start form. The
  // form opens beside the agent, or over the list in a new entry on a phone.
  const editStart = (body) => {
    if (anyBusy) return;
    if (!showList) env.pushHash('#/');
    setLauncher({ id: ++startSeq.current, entry: window.history.state?.yinzIndex, activeGroup: false, attempted: body,
      groupKey: body.group == null ? undefined : JSON.stringify([null, body.group]) });
    if (desktop) {
      setInspectorOpen(true);
      setStartClaim((n) => n + 1);
    }
  };
  const startFallback = () => {
    const button = document.querySelector('#workbench-bar #start-agent');
    return button && !button.disabled ? button : document.getElementById('main');
  };
  const listMain = useMemo(() => ({ get current() { return document.getElementById('main'); } }), []);
  // A phone detail offers the next waiting agent itself, since it hides the list.
  // Next replaces this entry, so Back still returns to the list.
  const focusDetail = useRef(false);
  const order = groups.flatMap((group) => group.rows);
  const others = explicit && !wide && triaging && state?.dataRequestId > triage.after
    ? order.filter((row) => row !== currentRow && row.state === 'waiting' && cardDetail(row, session)).map((row) => ({ row })) : [];
  const nextProps = explicit && !wide ? {
    count: others.length,
    find: () => setTriage((value) => value?.entry === entry ? value : { entry, after: agentsRequestId() }),
    open: () => {
      const target = cardDetail(waitingAfter(order, others, currentRow).row, session, env.agentTabs);
      focusDetail.current = true;
      // The next agent asks again once it is dealt with.
      setTriage(null);
      if (target.bind && peerStatus.has(target.id)) reopenPeer(target.id);
      env.replaceHash(detailHash(target));
    },
    takeFocus: () => {
      const take = focusDetail.current;
      focusDetail.current = false;
      return take;
    },
  } : null;
  // Closing an agent returns to the list, and its page takes the focus with it.
  useLayoutEffect(() => {
    if (route.closed && document.activeElement === document.body) document.getElementById('main')?.focus({ preventScroll: true });
  }, [route]);
  useLayoutEffect(() => {
    if (!detail || !wide) pluginTab.current = null;
  }, [!!detail, wide]);
  const inspectorProps = wide ? {
    mode: desktop ? 'column' : 'drawer', open: inspectorOpen || startPanel, focus: ownInspector && inspector.focus,
    setOpen: setDetailInspectorOpen, consumeFocus: consumeInspectorFocus,
    pluginTab, suspended: startPanel, claim: claimInspector, startClaim, busy: anyBusy,
  } : null;
  const startSheet = startForm ? html`<${StartSheet} key=${startForm.id} env=${env}
    groupKey=${startForm.activeGroup ? undefined : desktop ? livePageKey : startForm.groupKey}
    host=${desktop ? 'panel' : 'sheet'} lock=${startLock} attempted=${startForm.attempted} fallbackFocusRef=${listMain}
    attemptedError=${startForm.attemptedError} onAttemptedDone=${dropAttemptedError}
    frame=${desktop ? (form) => html`<${Inspector} mode="column" storage=${env.local} open=${true} tabs=${[]} setOpen=${endStart}
      consumeFocus=${() => {}} task=${{ id: 'task-start', key: `task-start:${startForm.id}`, title: 'Start agent', back: !!detail,
        busy: startLock.busy, onExit: endStart, fallbackFocus: startFallback, render: () => form }} />` : undefined}
    formId=${startForm.id}
    current=${() => launcherRef.current?.id === startForm.id && !launcherRef.current.launch
      && (tierRef.current === 'desktop' || window.history.state?.yinzIndex === launcherRef.current.entry)}
    onClose=${endStart}
    onUseActiveGroup=${(attempted) => {
      setLauncher({ id: ++startSeq.current, entry, activeGroup: true, attempted });
      // On wide detail routes the local groupKey names the detail's group; the
      // route's own group decides whether the closed group is shown.
      if (route.groupKey === JSON.stringify([data?.session, attempted.group])) {
        const beforeRefresh = agentsRequestId();
        refresh({ afterInflight: true });
        env.replaceHash('#/', { homeAfter: beforeRefresh });
      }
    }}
    onLaunched=${(launch) => { setLauncher({ id: startForm.id, entry: window.history.state?.yinzIndex, launch }); refresh(); }} />` : null;
  return html`<${PluginActionScope} items=${cardItems}><div class=${cx(wide && 'split-view', desktop && 'desktop-workbench',
    desktop && ((inspectorOpen && detail) || startPanel) && 'inspector-open')}>
    ${showList && html`<${ListView} env=${env} state=${listState} refresh=${refresh} agentsRequestId=${agentsRequestId} setWaitingForLaunch=${setListWait}
      agents=${agents} groups=${groups} selected=${selected} currentRow=${currentRow} route=${route} entry=${entry}
      wide=${wide} desktop=${desktop} waiting=${waiting} listJump=${listJump} resizePosition=${position?.route === route ? position : null} consumeResizePosition=${consumeResizePosition}
      peerStatus=${peerStatus} rejectPeer=${rejectPeer} reopenPeer=${reopenPeer}
      launch=${launchWait} endLaunch=${() => setLauncher((value) => value?.launch === launchWait ? null : value)}
      start=${start} startActive=${startPanel} finished=${desktop ? (row) => isFinished(seen, row) : undefined} />`}
    ${detail && html`<${DetailView} key=${visit.key} env=${env} route=${detail} implicit=${!explicit} listed=${currentRow}
      showBack=${!wide} wide=${wide} sectionReturn=${explicit ? route.sectionReturn : null} cardOrigin=${origin}
      groupKey=${wide ? selected?.key : detailGroupKey}
      setWaitingForLaunch=${setDetailWait} reportRetarget=${visit.retarget}
      storedSource=${storedSource} peerStatus=${status} rejectPeer=${rejectPeer} verifiedPeer=${verifiedPeer} list=${state}
      refreshAgents=${refresh} agentsRequestId=${agentsRequestId} inspector=${inspectorProps} waiting=${waiting} listJump=${listJump}
      reportBusy=${setDetailBusy} onEditStart=${editStart} others=${nextProps} />`}
    ${desktop && !detail && html`<${EmptyCenter} state=${listState} loaded=${!!data} group=${selected} refresh=${refresh} />`}
    ${startSheet}
  </div><//>`;
}

function currentRoute() {
  const hash = window.location.hash;
  const state = window.history.state;
  const home = hash === '#/' ? state?.yinzHome : undefined;
  const parsed = parseHash(hash, config.sections);
  // A Timeline opened from a section returns to it while that entry lasts.
  const origin = parsed.view === 'detail' ? state?.yinzSection : null;
  const originSection = origin && typeof origin === 'object' ? sectionById(origin.id) : null;
  const sectionReturn = originSection && (origin.path === '' || validSectionPath(origin.path))
    ? { id: originSection.id, label: originSection.label, path: origin.path } : null;
  return {
    ...parsed,
    hash,
    entry: state?.yinzIndex,
    lineage: state?.yinzLineage,
    sectionReturn,
    preferredGroupKey: home?.preferredGroupKey,
    // Request IDs start over on reload. The first successful read can settle this entry.
    homeAfter: home ? (home.documentId === documentId ? home.after : 0) : undefined,
    // Whether this page closed the agent, rather than reloading after it did.
    closed: home?.documentId === documentId,
  };
}

// Match the lifetime of the sign-in, including a tab-only token taking
// precedence over a remembered token in another tab.
function viewStorage() {
  return session.get(KEYS.token).value ? session : local;
}

function initialRoute() {
  const route = currentRoute();
  if (route.hash) return route;
  const saved = parseHash(viewStorage().get(KEYS.lastView).value, config.sections);
  if (saved.view === 'section') {
    // Registration was checked by parseHash. Sections need no agents read.
    window.history.replaceState(window.history.state, '', viewHash(saved));
    lastHash = window.location.hash;
    return currentRoute();
  }
  return saved.view === 'detail' || saved.groupKey ? { ...route, resume: saved } : route;
}

function App({ initialNotice }) {
  const push = useNotifications(api, visibility, desktopLayout);
  const siri = useSiriOperation(api);
  const [route, setRoute] = useState(initialRoute);
  const [agentTabs, setAgentTabs] = useState(() => new Map());
  useLayoutEffect(() => {
    if (route.resume) return undefined;
    const remember = () => {
      if (leaving || loggingOut || document.hidden || window.location.hash !== route.hash) return;
      const hash = viewHash(route);
      if (hash) viewStorage().set(KEYS.lastView, hash);
      else viewStorage().remove(KEYS.lastView);
    };
    remember();
    return visibility.subscribe(remember);
  }, [route]);
  const [toast, setToast] = useState(null);
  const [notice, setNoticeText] = useState(initialNotice);
  const [logoutProgress, setLogoutProgress] = useState('');
  const handleHash = useRef(null);
  const navigationVersion = useRef(0);
  const shownView = useRef(route.view);
  shownView.current = route.view;
  // A failure belongs to the page it happened on. Leaving keeps it only for the ordinary time.
  const shortenFailure = () => setToast((shown) => shown && shown.until > shown.read ? { ...shown, until: shown.read } : shown);
  useLayoutEffect(() => {
    let outgoingScroll;
    let sameHashFrame = 0;
    function onHash() {
      window.cancelAnimationFrame(sameHashFrame);
      sameHashFrame = 0;
      const capturedScroll = outgoingScroll;
      outgoingScroll = undefined;
      const hash = window.location.hash;
      if (hash === lastHash && window.history.state?.yinzIndex === lastEntry) return;
      navigationVersion.current += 1;
      const previousEntry = lastEntry;
      const pushed = markEntry();
      shortenFailure();
      // Phone Details has no list scrollport. Its link still belongs to
      // this entry only for the section it opened.
      const card = listScroll.get(previousEntry)?.card;
      const position = capturedScroll ?? (pushed ? visiblePosition() : null) ?? (card?.detail ? {} : null);
      if (position) {
        // A Forward traversal can revisit the same issue after focus moved in the list.
        if (card?.href === hash) position.card = card;
        listScroll.set(previousEntry, position);
      }
      lastHash = hash;
      const next = currentRoute();
      // `from` names the view being left, so views can move focus when the
      // control that navigated is gone (sections, and Agents or Timeline after one).
      setRoute({ ...next, navigation: { pushed, position: entryPosition(lastEntry, next), from: shownView.current } });
    }
    function onPop() {
      // Native restoration runs after popstate, while the outgoing group or section is still rendered.
      outgoingScroll = visiblePosition();
      // Traversing multiple entries can land on the same URL without a hashchange.
      if (window.location.hash === lastHash) sameHashFrame = window.requestAnimationFrame(onHash);
    }
    window.addEventListener('popstate', onPop);
    window.addEventListener('hashchange', onHash);
    handleHash.current = onHash;
    onHash();
    return () => {
      window.cancelAnimationFrame(sameHashFrame);
      window.removeEventListener('popstate', onPop);
      window.removeEventListener('hashchange', onHash);
    };
  }, []);
  const toasts = useRef(0);
  useEffect(() => {
    if (!toast || logoutProgress) return undefined;
    const t = window.setTimeout(() => setToast(null), Math.max(0, toast.until - Date.now()));
    return () => window.clearTimeout(t);
  }, [toast, logoutProgress]);
  const env = {
    agentTabs,
    rememberCard(card) {
      // Preserve the native link and keep the origin in this document only.
      listScroll.set(lastEntry, { ...visibleListPosition(), card });
    },
    rememberTab(key, tab) {
      setAgentTabs((tabs) => tabs.get(key) === tab ? tabs : new Map(tabs).set(key, tab));
    },
    push,
    siri,
    api,
    config,
    local,
    session,
    timelines,
    submissions,
    /** Whether this agent's prompt box is on screen. */
    onScreen: (id) => openAgent === id,
    /** Records that the user has just sent Esc to this agent. */
    interrupted: (ref, requestId) => interruptions.set(finishKey({ ref }), { at: Date.now(), requestId }),
    /** `fallback`: only for an agent that no list has named. */
    named(id, row, { fallback = false } = {}) {
      if (fallback && agentNames.has(id)) return;
      const title = Array.from(row.title || row.id);
      agentNames.set(id, paneTitle(row, title.length > NAME_LENGTH ? `${title.slice(0, NAME_LENGTH - 1).join('')}…` : title.join('')));
    },
    visibility,
    notice,
    clearNotice: () => setNoticeText(''),
    toast: (text, { tone = 'info' } = {}) => {
      const now = Date.now();
      toasts.current += 1;
      setToast({ id: toasts.current, text: String(text), tone, read: now + TOAST_MS, until: now + (tone === 'error' ? ERROR_TOAST_MS : TOAST_MS) });
    },
    pushHash: (hash, lineage, section) => {
      window.location.hash = hash;
      if (lineage || section) {
        const marks = { ...(lineage ? { yinzLineage: lineage } : {}), ...(section ? { yinzSection: section } : {}) };
        window.history.replaceState({ ...window.history.state, ...marks }, '', hash);
      }
      handleHash.current?.();
    },
    replaceHash: (hash, { homeAfter, preferredGroupKey } = {}) => {
      const state = { ...window.history.state };
      if (window.location.hash === hash && homeAfter === undefined && !state.yinzHome) return;
      if (window.location.hash !== hash) {
        const before = parseHash(window.location.hash, config.sections);
        const after = parseHash(hash, config.sections);
        const sameDetail = before.view === 'detail' && after.view === 'detail' &&
          before.id === after.id && before.bind === after.bind;
        if (!sameDetail) listScroll.delete(lastEntry);
        if (!sameDetail && before.view === 'detail') shortenFailure();
      }
      if (homeAfter === undefined) delete state.yinzHome;
      else state.yinzHome = { documentId, after: homeAfter, preferredGroupKey };
      window.history.replaceState(state, '', hash);
      lastHash = window.location.hash;
      navigationVersion.current += 1;
      setRoute(currentRoute());
    },
    canGoBack: () => !!window.history.state && window.history.state.yinzBack === true,
    navigationVersion: () => navigationVersion.current,
    logoutProgress,
    async logout(all) {
      if (loggingOut || leaving) return;
      loggingOut = true;
      setLogoutProgress(all ? 'Signing out on all devices…' : 'Signing out…');
      const r = await api.logout({ all });
      for (const storage of [local, session]) {
        storage.remove(KEYS.lastStart);
        storage.remove(KEYS.lastView);
      }
      toLogin(logoutNotice({ ...r, all }));
    },
  };
  // A reply can arrive after the user has moved on to another agent, whose page does not
  // show it. The way to the sign-in page tells its own reason.
  useEffect(() => submissions.subscribe((target, classification) => {
    if (leaving || loggingOut || env.onScreen(target.id)) return;
    const notice = outcomeNotice(classification, agentNames.get(target.id) ?? 'An agent');
    if (notice) env.toast(notice.text, notice.failed ? FAILED : undefined);
  }), []);
  const section = route.view === 'section' ? sectionById(route.id) : null;
  const renewed = section && !initialSections.some(s => s.id === section.id && s.registration === section.registration);
  // Each toast message is a new node, so repeating one shows and announces it again.
  return html`<div class="app">
    ${section
      ? html`<${SectionPage} env=${env} route=${route} section=${section} renewed=${renewed} tiers=${tiers} />`
      : html`<${AgentPages} route=${route} env=${env} />`}
    <div class="toast-stack">
      <div class=${cx('toast', toast && 'toast-visible', toast?.tone === 'error' && 'toast-error')} id="toast" role="status"
        title=${toast?.tone === 'error' ? 'Dismiss' : null} onPointerDown=${(event) => event.stopPropagation()} onMouseDown=${(event) => event.preventDefault()}
        onClick=${toast?.tone === 'error' ? () => setToast(null) : null}>${toast
        ? html`<span class="toast-text" key=${toast.id}>${toast.text}</span>` : ''}</div>
      <div class=${cx('toast logout-progress', logoutProgress && 'toast-visible')} id="logout-progress" role="status">${logoutProgress}</div>
    </div>
  </div>`;
}

function Connecting({ onReady }) {
  const [state, setState] = useState(null);
  useEffect(() => {
    const poller = createPoller({
      run: ({ signal }) => api.session({ signal }),
      intervalMs: 3600000,
      isHidden: visibility.isHidden,
      onUpdate: (s) => {
        setState(s);
        if (s.status === 'ok') {
          poller.stop();
          onReady();
        }
      },
    });
    const unsubscribe = visibility.subscribe(() => poller.visibilityChanged());
    poller.start();
    return () => {
      unsubscribe();
      poller.stop();
    };
  }, []);
  const failed = state && state.error && state.status !== 'unauthenticated';
  return html`<main class="connecting" id="connecting">
    <h1 class="header-title">${config.title}</h1>
    ${failed ? html`<p role="alert">${describeError(state.error)} Retrying…</p>`
      : html`<${Loading} class="loading-area" label="Connecting…" />`}
  </main>`;
}

function Root() {
  const [ready, setReady] = useState(false);
  const [notice] = useState(() => {
    const text = takeNotice(session);
    if (!local.available && !session.available) return 'This browser is blocking site storage. Drafts are kept on this page only and prompts cannot be sent safely.';
    return text;
  });
  return ready ? html`<${App} initialNotice=${notice} />` : html`<${Connecting} onReady=${() => setReady(true)} />`;
}

const mount = document.getElementById('app');
if (!tokens.get()) toLogin('');
else if (mount) render(html`<${Root} />`, mount);
