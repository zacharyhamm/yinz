// Hash routes (DOM-free):
//   #/                                         default agents page
//   #/g/<encoded JSON [session, group id]>       tab-group agents page
//   #/a/<encodeURIComponent(id)>?run=<run>&tab=timeline|term|split|details[&bind=0]
//   #/s/<section id>[/<path>]                    registered plugin section
// `bind=0` marks stored-run browsing (previous/original run links), which reads
// the run without the live agent binding. Routes never carry credentials.
// The tab records the requested view; `centerView` decides what the center shows.
// `split` (Timeline and Term) is a desktop view: it shows Term where Split does
// not fit at 720 px and wider, and Timeline on phones or without a live agent,
// while the URL keeps tab=split.

import { isScopedPeer, sameTarget, targetOf, validTarget } from './submission.js';
import { validSectionId, validSectionLabel } from './api.js';

export { isScopedPeer };

export const TABS = ['timeline', 'term', 'split', 'details'];

/**
 * The view the agent detail center shows for a requested tab. `tier` is 'phone'
 * (< 720 px), 'split' (720-1099 px, drawer inspector) or 'desktop' (>= 1100 px).
 * `actions` means a live, bound agent; `pending` a bound agent not yet confirmed
 * or ruled out.
 */
export function centerView(requested, { tier, actions = false, pending = false } = {}) {
  if (requested === 'details') return tier === 'phone' ? 'details' : 'timeline';
  if (requested === 'term') return actions || pending ? 'term' : 'timeline';
  if (requested === 'split') {
    if (tier === 'phone' || (!actions && !pending)) return 'timeline';
    if (!actions) return 'term';
    return tier === 'desktop' ? 'split' : 'term';
  }
  return 'timeline';
}

/** Why a control waits while its agent is looked up. Nothing says yet that it is unavailable. */
export const CONNECTING_REASON = 'Still connecting to this agent.';

/** Why the desktop Split segment is unavailable, or null when selecting it works. */
export function splitBlocked({ actions = false, connecting = false } = {}) {
  if (connecting) return CONNECTING_REASON;
  if (!actions) return 'Actions are disabled while the agent is unavailable.';
  return null;
}

const PEER_DETAIL_PREFIX = 'peer-detail:';

export function isPeerDetail(id) {
  return typeof id === 'string' && id.startsWith(PEER_DETAIL_PREFIX);
}

export function peerRow(row, servingSession) {
  if (typeof row.current_session === 'boolean') return !row.current_session;
  const owner = typeof row.tab_group_session === 'string' && row.tab_group_session.trim() !== ''
    ? row.tab_group_session : row.session;
  return typeof servingSession === 'string' && typeof owner === 'string' && owner.trim() !== '' &&
    owner !== servingSession;
}

export function controlTarget(row, servingSession) {
  if (!validTarget(row?.ref)) return null;
  if (peerRow(row, servingSession)) {
    if (!isScopedPeer(row.detail_id) || row.ref.id !== row.detail_id) return null;
  } else if (row.ref.id !== row.id || isPeerDetail(row.ref.id)) return null;
  return targetOf(row.ref);
}

// Local route IDs identify panes, which can host successive conversations.
export function agentTabKey(id, ref) {
  if (isScopedPeer(id) || !validTarget(ref) || ref.id !== id) return id;
  return JSON.stringify([id, ref.kind, ref.session_id]);
}

export function cardDetail(row, servingSession, agentTabs) {
  const peer = peerRow(row, servingSession);
  const scoped = peer && isScopedPeer(row.detail_id);
  if (peer && !scoped && !row.run) return null;
  const bind = scoped || !peer;
  const id = scoped ? row.detail_id : row.id;
  const saved = bind ? agentTabs?.get(agentTabKey(id, row.ref)) : undefined;
  return {
    id,
    run: row.run,
    // A waiting agent's own page picks its view: Timeline can answer some prompts.
    tab: saved ?? (bind && !row.run ? 'term' : bind && row.state === 'waiting' ? undefined : 'timeline'),
    bind,
  };
}

export function detailListRow(rows, id, servingSession) {
  if (isPeerDetail(id) && !isScopedPeer(id)) return null;
  const scoped = isScopedPeer(id);
  const matches = rows.filter((row) => row &&
    (scoped ? peerRow(row, servingSession) && row.detail_id === id
      : !peerRow(row, servingSession) && row.id === id));
  return matches.length === 1 ? matches[0] : null;
}

// Lineage records the card that opened an archive. Direct links carry only the ID and run.
export function detailCardRow(rows, route, servingSession) {
  if (route.bind) return detailListRow(rows, route.id, servingSession);
  if (!route.run) return null;
  const source = route.lineage;
  if (source != null) {
    if (source.id !== route.id || source.archive !== route.run || !source.run) return null;
    if (source.storedPeer) {
      const origins = rows.filter((row) => row.id === source.id && row.run === source.run);
      return origins.length === 1 && peerRow(origins[0], servingSession) ? origins[0] : null;
    }
    const bound = detailListRow(rows, source.id, servingSession);
    return bound?.run === source.run ? bound : null;
  }
  // Publishing a scoped selector doesn't change the identity of a stored public-ID link.
  const scoped = isPeerDetail(route.id);
  const matches = rows.filter((row) => row.run === route.run &&
    (scoped ? cardDetail(row, servingSession)?.id === route.id : row.id === route.id));
  return matches.length === 1 ? matches[0] : null;
}

export function validGroupId(id) {
  return Number.isInteger(id) && id >= 0 && id <= 0xffffffff;
}

export function groupHash(key) {
  return `#/g/${encodeURIComponent(key)}`;
}

// Section subpaths: '/'-separated segments of URL-safe ASCII and strict %XX
// escapes. None of these characters is in the WHATWG fragment percent-encode
// set, so browsers store the hash verbatim and reload or re-login restores the
// exact path. encodeURIComponent output always matches, and decodeURIComponent
// never throws on it.
const SECTION_SEGMENT = /^(?:[A-Za-z0-9\-._~!$&'()*+,;=:@]|%[0-9A-Fa-f]{2})+$/;
export const MAX_SECTION_PATH = 1024;

export function validSectionPath(path) {
  return typeof path === 'string' && path.length >= 1 && path.length <= MAX_SECTION_PATH &&
    path.split('/').every((segment) => SECTION_SEGMENT.test(segment));
}

export function sectionHash(id, path = '') {
  if (!validSectionId(id)) throw new TypeError('invalid section id');
  if (path === '') return `#/s/${id}`;
  if (!validSectionPath(path)) throw new TypeError('invalid section path');
  return `#/s/${id}/${path}`;
}

// Only accept the host's display fields. A section contributes no HTML or URL.
export function agentCardItems(raw, sections, agent = null, event = null) {
  if (!Array.isArray(raw) || !Array.isArray(sections)) return [];
  const items = [];
  const seen = new Set();
  for (const item of raw.slice(0, 8)) {
    if (!item || typeof item !== 'object') continue;
    const { id, section, registration, text, badge, path } = item;
    const owner = sections.find((s) => s.id === section && s.registration === registration);
    if (typeof id !== 'string' || !/^[a-zA-Z0-9_-]{1,32}$/.test(id) ||
        !validSectionId(section) || typeof registration !== 'string' || !registration || !owner ||
        typeof text !== 'string' || !text.trim() || text.length > 128 || /[\u0000-\u001f\u007f-\u009f]/.test(text) ||
        typeof badge !== 'boolean') continue;
    if (path !== undefined && (typeof path !== 'string' || !/^[a-zA-Z0-9_-]{1,32}\/[a-zA-Z0-9_-]{1,128}$/.test(path))) continue;
    const key = `${section}:${id}`;
    if (seen.has(key)) continue;
    seen.add(key);
    const mapped = { key, owner, text, badge, href: path === undefined ? null : sectionHash(section, path) };
    const tab = item.inspector;
    if (path && validSectionLabel(tab?.label) && Number.isSafeInteger(tab.publisher) && tab.publisher >= 0 &&
        typeof tab.version === 'string' && /^[a-f0-9]{64}$/.test(tab.version) &&
        /^[a-f0-9]{32}$/.test(registration) && owner.module?.startsWith(`/static/plugins/${section}/`)) {
      mapped.inspector = { id: `plugin-${tab.publisher}-${id}`, card: id, label: tab.label, path, version: tab.version };
    }
    const { label, selection } = item.action ?? {};
    const target = selection?.event;
    if (typeof label === 'string' && label.trim() && [...label].length <= 32 && !/[\u0000-\u001f\u007f-\u009f]/.test(label) &&
        selection?.card === id && typeof selection.token === 'string' && /^[a-f0-9]{64}$/.test(selection.token) &&
        sameTarget(agent, selection.agent) && (event ? target?.run === event.run && target.revision === event.revision &&
          target.kind === event.kind : target === null)) {
      // Echo only the verified selection. No publisher-supplied endpoint or submission fields.
      const ambiguous = sections.some(s => s.id !== owner.id && s.label === owner.label);
      mapped.action = {
        key: `${key}:${registration}:${selection.token}`,
        publisher: ambiguous ? `${owner.label} (${owner.id})` : owner.label,
        label, selection: { card: id, agent: targetOf(agent), event, token: selection.token },
      };
    }
    items.push(mapped);
  }
  return items;
}

// The list and history refresh independently. A pane ID alone can match a
// replacement conversation, and even the same conversation can change runs.
export function detailCardGroups(listed, live, run, sections) {
  if (!live || !listed?.plugin_cards || !sameTarget(controlTarget(listed), controlTarget(live)) ||
      (listed.run ?? null) !== (run ?? null) || (live.run ?? null) !== (run ?? null)) return [];
  const groups = new Map();
  for (const item of agentCardItems(listed.plugin_cards, sections, controlTarget(live))) {
    if (!groups.has(item.owner)) groups.set(item.owner, []);
    groups.get(item.owner).push(item);
  }
  return [...groups];
}

// A list match alone cannot confirm a recorded run. The two polls must agree
// on the exact mapping, section registration, path and conversation.
export function inspectorViews(groups, agent, run, versions) {
  const views = [];
  if (!groups || !validTarget(agent)) return views;
  for (const [section, items] of groups) {
    for (const { inspector } of items) {
      if (!inspector || (run && !versions?.includes(inspector.version))) continue;
      const { id, card, label, path, version } = inspector;
      const key = JSON.stringify([id, section.registration, version, agent.id, agent.kind, agent.session_id, run, path]);
      views.push({ id, key, label, section, path, card, agent, run: run ?? null });
    }
  }
  return views;
}

function parseSection(text, sections) {
  const m = /^#\/s\/([^/]*)(?:\/(.*))?$/s.exec(text);
  if (!m) return null;
  const [, id, path = ''] = m;
  const registered = Array.isArray(sections) && sections.some((section) => section?.id === id);
  if (!registered || !validSectionId(id)) return { view: 'list' };
  if (m[2] !== undefined && !validSectionPath(path)) return { view: 'list' };
  return { view: 'section', id, path };
}

export function parseHash(hash, sections = []) {
  const text = typeof hash === 'string' ? hash : '';
  const section = parseSection(text, sections);
  if (section) return section;
  const group = /^#\/g\/([^/?#]+)$/.exec(text);
  if (group) {
    try {
      const key = JSON.parse(decodeURIComponent(group[1]));
      if (Array.isArray(key) && key.length === 2) {
        const [session, id] = key;
        const hasSession = typeof session === 'string' && session.trim() !== '';
        if ((hasSession || session === null) && (id === null || (hasSession && validGroupId(id)))) {
          return { view: 'list', groupKey: JSON.stringify(key) };
        }
      }
    } catch {
      // Invalid group links open Agents home.
    }
    return { view: 'list' };
  }
  const m = /^#\/a\/([^?]+)(?:\?(.*))?$/.exec(text);
  if (!m) return { view: 'list' };
  let id;
  try {
    id = decodeURIComponent(m[1]);
  } catch {
    return { view: 'list' };
  }
  if (!id.trim()) return { view: 'list' };
  const params = new URLSearchParams(m[2] || '');
  const requested = params.get('tab');
  const tab = requested === 'screen' ? 'term' : TABS.includes(requested) ? requested : null;
  return { view: 'detail', id, run: params.get('run') || '', tab, bind: params.get('bind') !== '0' };
}

export function detailHash({ id, run, tab, bind = true }) {
  const params = new URLSearchParams();
  if (run) params.set('run', run);
  if (tab && TABS.includes(tab)) params.set('tab', tab);
  if (!bind) params.set('bind', '0');
  const query = params.toString();
  return `#/a/${encodeURIComponent(id)}${query ? `?${query}` : ''}`;
}

// Persist only the navigation fields, never arbitrary query parameters or
// per-entry history state. An explicit home link (#/) always starts fresh.
export function viewHash(route) {
  if (route.view === 'section') return sectionHash(route.id, route.path);
  if (route.view === 'detail') return detailHash(route);
  return route.groupKey ? groupHash(route.groupKey) : '';
}

// Resolve against a successful list read. A reused pane ID must not open a
// different recorded run, and an archive must never acquire a live binding.
export function resumeHash(saved, agents, session, groups) {
  if (saved.view === 'detail') {
    // Local pane IDs can be reused after a session is recreated.
    if (!saved.run && !isScopedPeer(saved.id)) return '';
    const row = detailCardRow(agents, saved, session);
    return row && (row.run || '') === saved.run ? detailHash(saved) : '';
  }
  return groups.some((group) => group.key === saved.groupKey) ? groupHash(saved.groupKey) : '';
}

/**
 * History-entry marker. The app records on each entry whether the entry behind it is
 * also this app's, so the in-app back button can pop instead of pushing the list.
 * An entry without a numeric `yinzIndex` is new: the first one this document sees
 * (lastIndex null) has nothing of ours behind it; later ones were created by a hash
 * navigation in this document, so the previous entry is ours. An entry that already
 * carries one is a traversal or reload and is left unchanged. Other state keys are kept.
 */
export function entryState(state, lastIndex) {
  const current = state && typeof state === 'object' ? state : null;
  if (current && Number.isInteger(current.yinzIndex)) return { state: current, lastIndex: current.yinzIndex, changed: false };
  const first = !Number.isInteger(lastIndex);
  const index = first ? 0 : lastIndex + 1;
  return { state: { ...(current || {}), yinzIndex: index, yinzBack: !first }, lastIndex: index, changed: true };
}
