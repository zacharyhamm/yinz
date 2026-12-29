// Timeline cache and navigation over the native history representation.
//
// Rust counterparts (keep in parity):
// - yinz_types::agent::history::{Cursor, Range} and Range::overlaps
//   (yinz-plugin-types/src/agent/history.rs): null timestamps sort before dated entries,
//   revision breaks ties; activity ranges exclude their prose boundaries and
//   different worker scopes never overlap.
// - agent_proto::conversation::activity_ranges / activity
//   (default-plugins/agent-proto/src/conversation.rs): native pages return grouped
//   ranged activity events (`revisions: []`, `range` set, `tool_calls` counted)
//   plus replacement intervals in `activity_ranges`.
// - HistoryCache::merge (yinz-screen/src/screen/palette_history.rs) and the web
//   palette adapters `adapt`/`navigation` (yinz-plugin-host/src/web_agents.rs):
//   remove cached activity overlapping any replacement interval, then merge by
//   revision and order by timestamp/revision. Navigation requests are followed as
//   returned, reapplying tz; the client never synthesizes newest+1.
//
// One intentional difference from HistoryCache: the `earlier` cursor is taken only
// from older pages and from the first page of a run, never from a later refresh or
// delivery, including after restoring a cached timeline. Native delivery replies
// repeat the newest page's `earlier` row (palette_history::conversation_refresh),
// which describes a boundary the cache already reaches. Adopting it after
// history is exhausted would offer "Load earlier" again.

import { agentCardItems, controlTarget } from './app-route.js';
import { sameTarget } from './submission.js';

// Archived headers carry the directory in "session · cwd". A live row also
// supplies it separately, including before the first run has been recorded.
export function timelineContext(live, header) {
  const clean = (value) => typeof value === 'string' ? value.trim() : '';
  const location = clean(header?.location);
  const directory = clean(live?.directory) || location.replace(/^.*? · /, '');
  const leaf = directory.split('/').filter(Boolean).at(-1);
  const project = clean(live?.project) || clean(header?.project);
  const branch = clean(live?.branch) || clean(header?.branch);
  const worktree = directory.includes('/') ? leaf || '/' : '';
  const settings = live ?? header;
  return [
    ['Worktree', worktree],
    ['Project', !worktree && project !== 'no project' && project],
    ['Branch', branch !== 'no branch' && branch !== worktree && branch],
    ['Model', clean(settings?.model)],
    ['Effort', clean(settings?.effort)],
  ].filter(([, value]) => value);
}

export const TOOL_KINDS = new Set(['tool_call', 'tool_result']);
export const TOOLS_PAGE_REVISIONS = 30;
const NO_RECORDED_HISTORY = 'No recorded history';

function timelineKey({ run, agent = null }, tz) {
  return JSON.stringify([run, agent, tz]);
}

/** Opened chat history for one authenticated app document. */
export class TimelineCache {
  // In insertion order, oldest snapshot first. Event payloads are immutable.
  #entries = new Map();
  #eventBytes = new WeakMap();
  // Optional labels have their own eviction order. Never evict transcript to keep them.
  #annotated = new Set();
  #bytes = 0;
  #budget;

  constructor(budget = 4 * 1024 * 1024) {
    this.#budget = budget;
  }

  #forget(key) {
    const entry = this.#entries.get(key);
    if (entry) {
      this.#annotated.delete(entry);
      this.#bytes -= entry.bytes;
      this.#entries.delete(key);
    }
  }

  #save(key, store) {
    this.#forget(key);
    const { run, earlier, received, cache: events } = store;
    let bytes = 128 + 2 * (key.length + JSON.stringify([earlier, received]).length);
    for (const event of events.values()) {
      let size = this.#eventBytes.get(event);
      if (size === undefined) {
        size = 64 + 2 * JSON.stringify(event).length;
        this.#eventBytes.set(event, size);
      }
      bytes += size;
      if (bytes > this.#budget) return;
    }
    if (bytes > this.#budget) return;
    while (this.#bytes + bytes > this.#budget) this.#forget(this.#entries.keys().next().value);
    const entry = { run, events, earlier, received, bytes };
    if (store.display?.notes.length) {
      entry.display = store.display;
      this.#annotated.add(entry);
      if (this.#annotated.size > 4) {
        const oldest = this.#annotated.values().next().value;
        this.#annotated.delete(oldest);
        delete oldest.display;
      }
    }
    this.#entries.set(key, entry);
    this.#bytes += bytes;
  }

  open({ run, agent = null }, tz) {
    const key = timelineKey({ run, agent }, tz);
    const history = this.#entries.get(key);
    if (history) {
      this.#entries.delete(key);
      this.#entries.set(key, history);
    }
    return new TimelineStore({ run, agent, history });
  }

  apply(store, tz, ticket, page) {
    const run = page?.run;
    const destination = typeof run === 'string' && run !== store.run
      ? this.#entries.get(timelineKey({ run, agent: store.agent }, tz)) : null;
    const result = store.apply(ticket, page, destination);
    if (!result.applied) return result;
    if (result.unavailable || result.rebuild) {
      for (const [key, snapshot] of this.#entries) {
        if (snapshot.run === run) this.#forget(key);
      }
    } else if (store.received) {
      // Merges replace the map, so snapshots can share it without copying events.
      this.#save(timelineKey(store, tz), store);
    }
    return result;
  }

  clear() {
    this.#annotated.clear();
    this.#entries.clear();
    this.#bytes = 0;
  }
}

function at(c) {
  return c && c.created_at_ms !== undefined ? c.created_at_ms : null;
}

/** Cursor order: null timestamps first, then timestamp, then revision. */
export function compareCursor(a, b) {
  const x = at(a);
  const y = at(b);
  if (x === null && y !== null) return -1;
  if (x !== null && y === null) return 1;
  if (x !== null && y !== null && x !== y) return x < y ? -1 : 1;
  return a.revision === b.revision ? 0 : a.revision < b.revision ? -1 : 1;
}

export function eventCursor(e) {
  return { created_at_ms: e.created_at_ms ?? null, revision: e.revision };
}

function worker(w) {
  return w === undefined ? null : w;
}

/** Port of Range::overlaps: exclusive boundaries, workers independent. */
export function rangeOverlaps(a, b) {
  if (worker(a.worker) !== worker(b.worker)) return false;
  if (a.end && b.start && compareCursor(a.end, b.start) <= 0) return false;
  if (b.end && a.start && compareCursor(b.end, a.start) <= 0) return false;
  return true;
}

/** A position strictly between the range's prose boundaries, in the same worker scope. */
export function rangeContains(range, cursor, scopeWorker = null) {
  if (worker(range.worker) !== worker(scopeWorker)) return false;
  if (range.start && compareCursor(cursor, range.start) <= 0) return false;
  if (range.end && compareCursor(cursor, range.end) >= 0) return false;
  return true;
}

export function isGrouped(e) {
  return !!e && e.range !== null && e.range !== undefined && typeof e.range === 'object';
}

export function isRawTool(e) {
  return !isGrouped(e) && TOOL_KINDS.has(e.kind);
}

export function eventKey(e) {
  return isGrouped(e) ? `t${e.revision}` : `e${e.revision}`;
}

export function sortEvents(events) {
  return [...events].sort((a, b) => compareCursor(eventCursor(a), eventCursor(b)) || (isGrouped(a) === isGrouped(b) ? 0 : isGrouped(a) ? -1 : 1));
}

function validEvent(e) {
  return !!e && typeof e === 'object' && Number.isSafeInteger(e.revision) && e.revision > 0
    && (e.created_at_ms === null || e.created_at_ms === undefined || Number.isFinite(e.created_at_ms));
}

/**
 * Port of HistoryCache::merge. Before merging a page, drop cached grouped activity
 * whose range overlaps any replacement interval (even intervals with no new event),
 * plus raw tool events positioned inside one (revisions[] compatibility). Ordinary
 * events then dedupe by revision. Grouped ranged activity keeps its range, worker,
 * tool_calls and request; it is never re-collapsed or dropped for empty revisions[].
 */
export function mergeEvents(cache, events, activityRanges, scopeWorker = null) {
  const ranges = Array.isArray(activityRanges) ? activityRanges.filter((r) => r && typeof r === 'object') : [];
  const next = new Map();
  for (const [key, old] of cache) {
    if (isGrouped(old) && ranges.some((r) => rangeOverlaps(old.range, r))) continue;
    if (isRawTool(old) && ranges.some((r) => rangeContains(r, eventCursor(old), old.worker ?? scopeWorker))) continue;
    next.set(key, old);
  }
  for (const e of Array.isArray(events) ? events : []) {
    if (validEvent(e)) next.set(eventKey(e), e);
  }
  return next;
}

/**
 * revisions[] compatibility (formerly yinz_bus::command_palette::collapse_tools):
 * consecutive raw tool_call/tool_result events — across page boundaries, since this
 * runs over the merged cache — become one `{kind:"tools"}` item with summed
 * tool_calls, split at 30 revisions. Prose or ranged activity breaks a group, and
 * different workers never merge. Native ranged groups pass through unchanged.
 */
export function displayItems(sorted, { run } = {}) {
  const items = [];
  let group = null;
  const flush = () => {
    if (group) items.push(group);
    group = null;
  };
  for (const e of sorted) {
    if (isRawTool(e)) {
      const w = worker(e.worker);
      if (!group || group.worker !== w || group.revisions.length >= TOOLS_PAGE_REVISIONS) {
        flush();
        group = {
          key: `c${e.revision}`,
          kind: 'tools',
          compat: true,
          worker: w,
          revision: e.revision,
          revisions: [],
          tool_calls: 0,
          created_at_ms: e.created_at_ms ?? null,
          time: e.time,
          events: [],
          request: null,
        };
      }
      group.revisions.push(e.revision);
      group.events.push(e);
      group.tool_calls += Number.isInteger(e.tool_calls) && e.tool_calls > 0 ? e.tool_calls : e.kind === 'tool_call' ? 1 : 0;
      group.request = { op: 'tools', run, revisions: [...group.revisions] };
      continue;
    }
    flush();
    items.push({ ...e, key: eventKey(e), compat: false });
  }
  flush();
  return items;
}

// ClientTimeZone::timestamp (yinz-runtime/src/client_time.rs): "Dec. 21st, 2026, 4:12pm".
const SERVER_TIME = /^[A-Z][a-z]+\.? \d{1,2}(?:st|nd|rd|th), \d{4}, (\d{1,2}(?::\d{2})?[ap]m)$/;

/** The time of day in a server time. Any other text, such as "Time unavailable", stays whole. */
export function clockText(time) {
  return SERVER_TIME.exec(time)?.[1] ?? time;
}

/** The browser's local midnight that starts the day of `ms`, or null without a time. */
export function dayStart(ms) {
  if (!Number.isFinite(ms)) return null;
  const day = new Date(ms).setHours(0, 0, 0, 0);
  return Number.isNaN(day) ? null : day;
}

/** Today, Yesterday or a date, for two local midnights. A day can have 23 or 25 hours. */
export function dayLabel(day, today) {
  const days = Math.round((today - day) / 86400000);
  if (days === 0) return 'Today';
  if (days === 1) return 'Yesterday';
  const date = new Date(day);
  return date.toLocaleDateString('en-US', { weekday: 'short', month: 'short', day: 'numeric',
    year: date.getFullYear() === new Date(today).getFullYear() ? undefined : 'numeric' });
}

/**
 * Items as Timeline shows them: a `{ key, day }` divider before the first item of each
 * local day, and `clock`, the time without its date, on each item. Items are in time
 * order, so a day has one divider, whose key holds when older items join before it.
 */
export function timelineRows(items, today) {
  const rows = [];
  let last = null;
  for (const item of items) {
    const day = dayStart(item.created_at_ms);
    if (day !== null && day !== last) rows.push({ key: `day${day}`, day: dayLabel(day, today) });
    last = day ?? last;
    rows.push({ ...item, clock: clockText(item.time) });
  }
  return rows;
}

function singleEvent(event, run) {
  return validEvent(event) && !isGrouped(event) && !isRawTool(event) && event.kind !== 'tools'
    && Array.isArray(event.revisions) && event.revisions.length === 1 && event.revisions[0] === event.revision
    && event.request?.op === 'event' && event.request.run === run && event.request.revision === event.revision;
}

// Each response renews the live mappings, including on pages with no new events.
// Only keep a cached label if the host still lists its revision/text version.
function mergeDisplay(store, page, previous, delayed) {
  const data = page.plugin_timeline;
  if (!data) return null;
  const target = controlTarget(page.live);
  // A restored earlier page can arrive before the first delivery. Merge its
  // bounded labels under its own target, but only the delivery sets meta.live
  // and lets pluginItems expose them. The newer ticket still owns the versions.
  const live = store.confirmed ? store.meta.live : page.live;
  if (!target || target.id !== store.agent || !sameTarget(target, controlTarget(live)) ||
      page.agent_gone || store.meta.agent_gone || page.live.run !== store.run || live.run !== store.run ||
      data.run !== store.run || !Array.isArray(data.notes) || !Array.isArray(data.links)) return null;
  const prior = sameTarget(target, previous?.target) ? previous : null;
  const revisions = new Set(page.events.map(e => e?.revision));
  const incoming = data.notes.slice(0, 8).filter(group => Array.isArray(group?.events) && group.events.length <= 16 &&
    Array.isArray(group.versions) && group.versions.length <= 16);
  const current = delayed ? prior?.notes ?? [] : incoming;
  const notes = [];
  for (const group of current) {
    const matches = n => n.section === group.section && n.registration === group.registration && n.id === group.id;
    const old = prior?.notes.find(matches);
    const fresh = incoming.find(matches);
    const valid = note => typeof note?.version === 'string' && note.version && group.versions.includes(note.version) &&
      singleEvent(store.cache.get('e' + note.revision), store.run);
    const events = old?.events.filter(note => valid(note) && (delayed || !revisions.has(note.revision))) ?? [];
    for (const note of fresh?.events ?? []) {
      if (valid(note) && revisions.has(note.revision) && !events.some(e => e.revision === note.revision) &&
          fresh.events.filter(n => n?.revision === note.revision).length === 1) events.push(note);
    }
    if (events.length <= 16) notes.push({ ...group, events });
  }
  const inspectors = delayed ? prior?.inspectors : Array.isArray(data.inspectors) ? data.inspectors.slice(0, 8) : [];
  return { target, notes, inspectors, links: delayed ? prior?.links ?? [] : data.links };
}

/**
 * Per-view navigation state. `agent` is the optional live binding: current-run
 * reads carry it (the native layer keeps it on earlier/continue/latest/received),
 * stored-run browsing (previous/origin, run-only) never does. Every read takes a
 * ticket; tickets from before a retarget or reset are fenced.
 */
export class TimelineStore {
  constructor({ run, agent = null, worker: scope = null, query = '', history = null }) {
    this.worker = scope;
    this.query = query;
    this.gen = -1;
    this.serial = 0;
    this.reset({ run, agent, history });
  }

  initialRequest() {
    const r = { op: 'history', run: this.run };
    if (this.agent) r.agent = this.agent;
    if (this.worker) r.worker = this.worker;
    if (this.query) r.query = this.query;
    return r;
  }

  /** The returned delivery request (inclusive after_revision), or the initial read. */
  refreshRequest() {
    return this.received || this.initialRequest();
  }

  earlierRequest() {
    return this.earlier;
  }

  latestRequest() {
    return this.navigation.latest || this.initialRequest();
  }

  /** Lineage links: stored-run browsing, intentionally without an agent binding. */
  lineageRequest(which) {
    const r = this.navigation[which];
    return r && r.op === 'history' ? r : null;
  }

  ticket(kind) {
    return { gen: this.gen, serial: ++this.serial, kind, run: this.run, after: this.received?.after_revision };
  }

  /** Fence in-flight reads and reset the timeline, optionally restoring a snapshot. */
  reset({ run = this.run, agent = this.agent, history = null } = {}) {
    this.gen += 1;
    this.run = run;
    this.agent = agent || null;
    this.cache = history?.events ?? new Map();
    this.display = null;
    this.savedDisplay = history?.display;
    this.displaySerial = 0;
    this.earlier = history?.earlier ?? null;
    this.received = history?.received ?? null;
    this.navigation = {};
    this.loaded = !!history;
    this.confirmed = false;
    this.validateRestoredCursor = !!history;
    this.meta = {
      live: null,
      header: null,
      header_html: '',
      details_html: '',
      agent_gone: false,
      previous_run: null,
      origin_run: null,
      status: '',
      retargetedAt: null,
    };
  }

  apply(ticket, page, destination = null) {
    if (!ticket || ticket.gen !== this.gen) return { applied: false, reason: 'fenced' };
    if (!page || typeof page !== 'object' || typeof page.run !== 'string' || !Array.isArray(page.events)) {
      return { applied: false, reason: 'malformed' };
    }
    const older = ticket.kind === 'earlier';
    const switched = page.retargeted === true || page.run !== this.run;
    // An older page can never belong to a replacement run.
    if (older && switched) {
      if ((this.display || !this.confirmed) && ticket.serial >= this.displaySerial) {
        // The older read discovered a replacement. Hide this run's links while
        // the bound tail read catches up, without merging the replacement here.
        this.display = null;
        this.savedDisplay = null;
        this.displaySerial = ticket.serial;
        return { applied: false, reason: 'fenced', displayChanged: true };
      }
      return { applied: false, reason: 'fenced' };
    }
    const navigation = page.navigation && typeof page.navigation === 'object' ? page.navigation : {};
    const recv = navigation.received;
    const unavailable = page.status === NO_RECORDED_HISTORY && page.events.length === 0 && !recv;
    const delivery = !switched && ticket.kind === 'received';
    if (delivery && this.validateRestoredCursor && Number.isSafeInteger(recv?.after_revision)) {
      if (recv.after_revision < ticket.after) {
        this.reset();
        return { applied: true, rebuild: true };
      }
      this.validateRestoredCursor = false;
    }
    const previousRun = this.run;
    const previousLive = this.meta.live;
    if (switched || unavailable) {
      this.reset({ run: page.run, history: unavailable ? null : destination });
      if (switched) this.meta.retargetedAt = previousRun;
    }
    // See the header: later non-older pages carry the newest page's stale boundary.
    if (!unavailable && (older || !this.loaded)) this.earlier = navigation.earlier || null;
    if (!older || unavailable) {
      // Latest and retarget replies show the chronological tail. A restored
      // delivery cursor still needs to catch up on revisions outside that page.
      if (recv && (!this.received || (delivery && recv.after_revision >= this.received.after_revision))) {
        this.received = recv;
      }
      this.confirmed = true;
      this.navigation = navigation;
      let live = page.live || null;
      // Carry a prompt forward only while its owner lookup is unavailable.
      if (live?.question_unavailable && (previousLive?.pending_question || previousLive?.pending_permission)
          && !switched && !page.agent_gone && live.run === page.run
          && previousLive.run === live.run && sameTarget(previousLive.ref, live.ref)) {
        live = { ...live, pending_question: previousLive.pending_question, pending_permission: previousLive.pending_permission };
      }
      this.meta = {
        ...this.meta,
        live,
        header: page.header || null,
        header_html: typeof page.header_html === 'string' ? page.header_html : '',
        details_html: typeof page.details_html === 'string' ? page.details_html : '',
        agent_gone: page.agent_gone === true,
        previous_run: page.previous_run ?? null,
        origin_run: page.origin_run ?? null,
        status: typeof page.status === 'string' ? page.status : '',
      };
    }
    this.cache = mergeEvents(this.cache, page.events, page.activity_ranges, this.worker);
    // Native suppression compares full text, worker and turn before rendering.
    if (Array.isArray(page.suppressed_result_revisions)) {
      for (const revision of page.suppressed_result_revisions) {
        const key = `e${revision}`;
        if (this.cache.get(key)?.kind === 'result') this.cache.delete(key);
      }
    }
    // An earlier read and a poll can cross. A late page cannot restore an
    // unloaded registration or overwrite a newer link.
    if (!unavailable && ticket.serial >= this.displaySerial) {
      this.display = mergeDisplay(this, page, this.display ?? this.savedDisplay, false);
      this.displaySerial = ticket.serial;
      this.savedDisplay = null;
    } else if (!unavailable && this.display) {
      const merged = mergeDisplay(this, page, this.display, true);
      if (merged) this.display = merged;
    }
    // A missing archive is confirmed, but the next successful reply starts anew.
    this.loaded = !unavailable;
    return { applied: true, retargeted: switched && previousRun !== null, unavailable };
  }

  inspectorVersions() {
    return sameTarget(this.display?.target, controlTarget(this.meta.live)) && this.meta.live.run === this.run
      ? this.display.inspectors : null;
  }

  pluginItems(sections) {
    const notes = new Map();
    const display = this.display;
    if (!display || !sameTarget(display.target, controlTarget(this.meta.live)) || this.meta.live.run !== this.run) {
      return { links: [], notes };
    }
    for (const group of display.notes) {
      for (const { revision, text, action } of group.events) {
        if (!singleEvent(this.cache.get('e' + revision), this.run)) continue;
        if (!notes.has(revision)) notes.set(revision, []);
        notes.get(revision).push({ ...group, text, action, path: undefined });
      }
    }
    for (const [revision, values] of notes) {
      const event = { run: this.run, revision, kind: this.cache.get('e' + revision).kind };
      notes.set(revision, agentCardItems(values, sections, display.target, event));
    }
    return { links: agentCardItems(display.links, sections).filter(item => item.href), notes };
  }

  events() {
    return sortEvents(this.cache.values());
  }

  items() {
    return displayItems(this.events(), { run: this.run });
  }

  /** Actions are disabled while the bound agent is gone; history stays readable. */
  get actionsEnabled() {
    return !!this.agent && !this.meta.agent_gone && !!this.meta.live;
  }
}

/**
 * Range tools reader: the separate `page` extension advances bounded 30-record
 * pages through `page.navigation.earlier` (older records).
 */
export class ToolsReader {
  constructor(request) {
    this.first = request;
    this.pages = []; // oldest first
    this.gen = 0;
    this.next = null;
    this.done = false;
  }

  firstRequest() {
    return this.first;
  }

  nextRequest() {
    return this.done ? null : this.next;
  }

  ticket() {
    return { gen: this.gen };
  }

  apply(ticket, reader) {
    if (!ticket || ticket.gen !== this.gen || !reader || typeof reader !== 'object') return false;
    this.pages.unshift(reader);
    const page = reader.page && typeof reader.page === 'object' ? reader.page : null;
    const earlier = page && page.navigation && page.navigation.earlier;
    this.next = earlier && earlier.op === 'tools' ? earlier : null;
    this.done = !this.next;
    return true;
  }

  records() {
    return this.pages.flatMap((r) => (r.page && Array.isArray(r.page.events) ? r.page.events : []));
  }
}

// The argument worth reading first, by tool: a command, a file, a search or a page.
const MAIN_ARGUMENTS = ['command', 'cmd', 'file_path', 'notebook_path', 'pattern', 'query', 'path', 'url', 'prompt'];

/**
 * The value of JSON text cut at any point: closes what the cut left open, or drops the
 * last incomplete member. Undefined when neither parses.
 */
function repairedJson(text) {
  const open = []; // { close, last }: the bracket due and the end of the last whole member
  let quoted = false;
  let escaped = 0; // characters left in the current escape sequence
  let end = 0; // where the text can be cut without splitting an escape or a token
  for (let i = 0; i < text.length; i += 1) {
    const c = text[i];
    if (escaped) {
      escaped = c === 'u' && escaped === 1 ? 4 : escaped - 1;
      if (!escaped) end = i + 1;
    } else if (quoted) {
      if (c === '\\') escaped = 1;
      else {
        quoted = c !== '"';
        end = i + 1;
      }
    } else if (c === '"') {
      quoted = true;
      end = i + 1;
    } else if (c === '{' || c === '[') {
      end = i + 1;
      open.push({ close: c === '{' ? '}' : ']', last: end });
    } else if (c === '}' || c === ']') {
      open.pop();
      end = i + 1;
    } else if (c === ',' && open.length) {
      open.at(-1).last = i;
      end = i;
    }
  }
  if (!open.length) return undefined; // Not cut, so it is some other text.
  const close = open.map((container) => container.close).reverse().join('');
  for (const head of [text.slice(0, end) + (quoted ? '"' : ''), text.slice(0, open.at(-1)?.last ?? 0)]) {
    try {
      const value = JSON.parse(head + close);
      if (Object.keys(value).length) return value;
    } catch { /* The cut fell in a key, a number or a literal. */ }
  }
  return undefined;
}

function parsed(payload) {
  // The server cuts a long JSON payload and relabels it as text (Payload::bound in
  // yinz-agent-types/src/tool_capture.rs). Its JSON is compact, without raw newlines.
  if (payload?.format === 'text' && payload.truncated && /^[{[][^\n]*$/.test(payload.text)) return repairedJson(payload.text);
  if (payload?.format !== 'json') return undefined;
  try {
    return JSON.parse(payload.text);
  } catch {
    return undefined;
  }
}

function plainText(value) {
  if (typeof value === 'string') return value;
  return Array.isArray(value) && value.length && value.every((part) => typeof part === 'string') ? value.join(' ') : null;
}

function argumentsText(payload) {
  const value = parsed(payload);
  if (!value || typeof value !== 'object' || Array.isArray(value)) return { main: payload?.text || '', rest: '' };
  const key = MAIN_ARGUMENTS.find((name) => plainText(value[name])?.trim());
  if (!key) return { main: '', rest: Object.keys(value).length ? JSON.stringify(value, null, 2) : '' };
  const { [key]: main, ...others } = value;
  return { main: plainText(main), rest: Object.keys(others).length ? JSON.stringify(others, null, 2) : '' };
}

function outputText(payload) {
  if (!payload) return '';
  const value = parsed(payload);
  if (value === undefined) return payload.text;
  if (typeof value === 'string') return value;
  // A command can print JSON itself. Read only the shapes that tools return, and show
  // any other value whole: a cut one as it came.
  const cut = payload.format !== 'json';
  if (typeof value?.stdout === 'string' || typeof value?.stderr === 'string') {
    return [value.stdout, value.stderr].filter((text) => typeof text === 'string' && text).join('\n');
  }
  if (typeof value?.file?.content === 'string') return value.file.content;
  const parts = Array.isArray(value) ? value : value?.content;
  // Claude's Grep and Write results name their mode or file beside the content.
  if (typeof parts === 'string' && (typeof value.mode === 'string' || typeof value.filePath === 'string'
      || (!cut && Object.keys(value).length === 1))) return parts;
  if (Array.isArray(parts) && parts.length && parts.every((part) => typeof part?.text === 'string')) {
    return parts.map((part) => part.text).join('\n');
  }
  return cut ? payload.text : JSON.stringify(value, null, 2);
}

// A tools event's Markdown is the event's text, a newline, and the captured record as
// one JSON line (conversation_view in yinz-plugin-host/src/palette_history.rs).
function capture(event) {
  const text = typeof event?.markdown === 'string' ? event.markdown : '';
  try {
    const value = JSON.parse(text.slice(text.lastIndexOf('\n') + 1));
    return typeof value?.name === 'string' && typeof value.status === 'string' ? value : null;
  } catch {
    return null;
  }
}

/**
 * Tool events as readable records, oldest first. A call and its result
 * share one record. An event without a readable capture keeps its text in `raw`.
 */
export function toolRecords(events) {
  const records = [];
  const calls = new Map();
  for (const event of Array.isArray(events) ? events : []) {
    const time = typeof event?.time === 'string' ? event.time : '';
    const tool = capture(event);
    if (!tool) {
      records.push({ key: event?.revision, time, raw: typeof event?.markdown === 'string' ? event.markdown.trimEnd() : '' });
      continue;
    }
    const call = tool.call_id ? JSON.stringify([tool.worker_id, tool.call_id]) : null;
    let record = call && calls.get(call);
    if (!record) {
      record = { key: call ?? event.revision, main: '', rest: '', output: '', error: '' };
      records.push(record);
      if (call) calls.set(call, record);
    }
    // A result repeats its call's arguments, sometimes cut shorter.
    const { main, rest } = tool.arguments?.truncated && (record.main || record.rest) ? record : argumentsText(tool.arguments);
    Object.assign(record, {
      name: tool.name, status: tool.status, time,
      durationMs: Number.isFinite(tool.duration_ms) ? tool.duration_ms : record.durationMs,
      main: main || record.main, rest: rest || record.rest,
      output: outputText(tool.output) || record.output, error: outputText(tool.error) || record.error,
      truncated: !!(record.truncated || event.truncated || tool.payload_omitted
        || [tool.arguments, tool.output, tool.error].some((payload) => payload?.truncated)),
    });
  }
  return records;
}
