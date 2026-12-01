// Hash routes (DOM-free):
//   #/                                         default agents page
//   #/g/<encoded JSON [session, group id]>       tab-group agents page
//   #/a/<encodeURIComponent(id)>?run=<run>&tab=timeline|term|details[&bind=0]
// `bind=0` marks stored-run browsing (previous/original run links), which reads
// the run without the live agent binding. Routes never carry credentials.

import { isScopedPeer, targetOf, validTarget } from './submission.js';

export { isScopedPeer };

export const TABS = ['timeline', 'term', 'details'];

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

export function cardDetail(row, servingSession) {
  const peer = peerRow(row, servingSession);
  const scoped = peer && isScopedPeer(row.detail_id);
  if (peer && !scoped && !row.run) return null;
  const bind = scoped || !peer;
  return {
    id: scoped ? row.detail_id : row.id,
    run: row.run,
    tab: !bind || (row.run && row.state !== 'waiting') ? 'timeline' : 'term',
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

// Stored links can come from an unbound peer card or from live run lineage.
// The run disambiguates cards whose public agent IDs collide across sessions.
export function detailCardRow(rows, route, servingSession) {
  if (route.bind) return detailListRow(rows, route.id, servingSession);
  if (!route.run) return null;
  const source = route.lineage;
  if (source?.storedPeer && source.id === route.id && source.archive === route.run && source.run) {
    const origins = rows.filter((row) => row.id === source.id && row.run === source.run);
    return origins.length === 1 && peerRow(origins[0], servingSession) ? origins[0] : null;
  }
  // Publishing a scoped selector doesn't change the identity of a stored public-ID link.
  const scoped = isPeerDetail(route.id);
  const matches = rows.filter((row) => row.run === route.run &&
    (scoped ? cardDetail(row, servingSession)?.id === route.id : row.id === route.id));
  if (matches.length) return matches.length === 1 ? matches[0] : null;
  if (source?.id !== route.id || source.archive !== route.run || !source.run) return null;
  const bound = detailListRow(rows, route.id, servingSession);
  return bound?.run === source.run ? bound : null;
}

export function validGroupId(id) {
  return Number.isInteger(id) && id >= 0 && id <= 0xffffffff;
}

export function groupHash(key) {
  return `#/g/${encodeURIComponent(key)}`;
}

export function parseHash(hash) {
  const text = typeof hash === 'string' ? hash : '';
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
