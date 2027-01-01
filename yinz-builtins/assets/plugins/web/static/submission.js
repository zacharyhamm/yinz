// Prompt draft/submission state machine shared by the composer and retry UI.
//
// Safety rules (docs/PLUGIN_PROTOCOL.md "Native agent views"):
// - The editable draft, the complete target {id,kind,session_id}, the frozen
//   attempted text and its generated submission id are persisted to
//   sessionStorage and read back BEFORE any prompt fetch. If that fails, Send is
//   blocked and the draft stays in memory for copying.
// - A pending submission is immutable; edits change only the separate draft.
// - Sending moves the text out of the draft in the write that records the attempt,
//   so the next words typed are a message of their own. An attempt that was not
//   delivered returns its text to a blank draft. Text typed meanwhile is never
//   joined to it: a refused text is then kept beside the failure instead.
// - Only native outcomes "submitted" (prompt hook), "steered" (text and Enter
//   delivered to a working agent) or "command_sent" (command delivery) for the
//   matching target and id clear the attempt.
//   HTTP 2xx, `acknowledged` and
//   `prompt_delivery: "started"` are never success.
// - Uncertain outcomes keep the exact identity, text and id with an explicit
//   "Retry same submission" (same id) or "Discard". Nothing is ever resent
//   automatically, including after login, reload or re-entry.
// - Target changes never redirect an attempt: the original record is disabled
//   and only an explicit user decision starts a draft for the replacement.
//   Text that was never sent follows the pane to its new conversation while the
//   user is typing it (`followDraft`), and its first send is held.
// - A refusal caused by an earlier unconfirmed submission names it; only an
//   explicit "Discard unconfirmed submission" asks native to release that claim.
//   Discarding never sends terminal input or resends the prompt.

import { KEYS, describeError, utf8Length } from './api.js';

export const UNKNOWN_TEXT = 'Outcome unknown — check the timeline';
export const STEERED_TEXT = 'Sent. The agent will pick it up at its next opportunity.';
export const MAX_PROMPT_BYTES = 32768;
export const DISCARDED_TEXT = 'Discarded the unconfirmed submission. Send again when ready.';
// How long after a slash command a new conversation counts as its doing.
export const COMMAND_FOLLOW_MS = 60000;
export const MOVED_TEXT = 'This agent started a new conversation.';
const DELIVERED = new Set(['submitted', 'steered', 'command_sent']);
const RECORD_VERSION = 1;
const HTTP_TARGET_CHANGED = 'The agent changed or disappeared. This prompt was not sent to any replacement.';
const TARGET_OUTCOMES = new Set(['target_changed', 'target_closed', 'target_not_found', 'not_agent', 'target_exited']);
// Rejected by native policy before dispatch: definitely not delivered.
const DEFINITE_HTTP = new Set([400, 403, 404, 408, 413, 415, 429]);

/** A native submission ID, or null. */
function submissionId(v) {
  return typeof v === 'string' && /^[A-Za-z0-9._-]{1,64}$/.test(v) ? v : null;
}

function nativeMessage(response) {
  return typeof response.message === 'string' && response.message.trim() ? response.message.trim().slice(0, 300) : null;
}

function identity(v) {
  return typeof v === 'string' && v.trim() !== '' && !/[\u0000-\u001f\u007f-\u009f]/.test(v) && utf8Length(v) <= 512;
}

export function validTarget(t) {
  return !!t && identity(t.id) && identity(t.kind) && identity(t.session_id);
}

export function isScopedPeer(id) {
  return typeof id === 'string' && /^peer-detail:v1:[0-9a-f]{64}$/.test(id);
}

export function sameTarget(a, b) {
  return !!a && !!b && a.id === b.id && a.kind === b.kind && a.session_id === b.session_id;
}

export function targetOf(t) {
  return { id: t.id, kind: t.kind, session_id: t.session_id };
}

export function targetKey(t) {
  return KEYS.submissionPrefix + [t.id, t.kind, t.session_id].map(encodeURIComponent).join('|');
}

function agentPrefix(id) {
  return `${KEYS.submissionPrefix}${encodeURIComponent(id)}|`;
}

/** Native prompt text rules: nonblank, <= 32 KiB UTF-8, no controls except \n and \t. */
export function promptProblem(text) {
  if (typeof text !== 'string' || text.trim() === '') return 'Write a prompt first.';
  if (utf8Length(text) > MAX_PROMPT_BYTES) return 'The prompt is longer than 32 KiB.';
  if (/[\u0000-\u0008\u000b-\u001f\u007f-\u009f]/.test(text)) return 'The prompt contains control characters.';
  return null;
}

/**
 * `moved` marks a draft that followed the pane to a conversation it was not written for.
 * `replaced` is { draft, text } while the box holds the past prompt `text` as it was chosen in
 * place of the user's own `draft`. An attempt to send that prompt keeps it as its own.
 */
function emptyRecord(target) {
  return { v: RECORD_VERSION, target: targetOf(target), draft: '', moved: false, replaced: null, pending: null, lastFailure: null, incompatible: null, adopted: null };
}

/**
 * An undelivered attempt comes back to `rec`: only a blank draft takes its text, and with it
 * the draft that the text had replaced.
 */
function takeBack(rec, { text, replaced }) {
  if (rec.draft.trim()) return;
  rec.draft = text;
  rec.replaced = replaced ?? null;
}

/** A stored `replaced` that belongs to `text`, or null. */
function storedReplaced(raw, text) {
  return typeof raw?.draft === 'string' && raw.draft.trim() && raw.text === text ? { draft: raw.draft, text } : null;
}

/** Texts on their own lines, oldest first, without blanks and repeats. */
function joined(...texts) {
  return texts.filter((text, i) => text && text.trim() && texts.indexOf(text) === i).join('\n');
}

/** A failure that still holds a text outlives a later attempt; its named claim does not. */
function keptFailure(failure) {
  return failure?.text ? { ...failure, unconfirmed: null } : null;
}

/** Everything the user wrote for this record, in the order they wrote it. */
export function savedText(rec) {
  return joined(rec.lastFailure?.text, rec.pending?.text, rec.draft);
}

function normalize(raw, target) {
  if (!raw || typeof raw !== 'object' || raw.v !== RECORD_VERSION || !sameTarget(raw.target, target)) return null;
  const rec = emptyRecord(target);
  rec.draft = typeof raw.draft === 'string' ? raw.draft : '';
  rec.moved = raw.moved === true && rec.draft.trim() !== '';
  rec.replaced = storedReplaced(raw.replaced, rec.draft);
  const p = raw.pending;
  if (p && typeof p === 'object' && typeof p.submission_id === 'string' && typeof p.text === 'string') {
    rec.pending = {
      submission_id: p.submission_id,
      text: p.text,
      // Rehydrated attempts are never resent: a reload while sending cannot know what happened.
      state: 'unknown',
      attempts: Number.isInteger(p.attempts) ? p.attempts : 1,
      created_ms: Number.isFinite(p.created_ms) ? p.created_ms : null,
      message: typeof p.message === 'string' ? p.message : null,
      not_sent: p.not_sent === true,
      replaced: storedReplaced(p.replaced, p.text),
    };
    if (p.state === 'sending') {
      rec.pending.message = 'The page reloaded before the outcome arrived.';
      takeBack(rec, rec.pending);
    }
  }
  if (raw.lastFailure && typeof raw.lastFailure === 'object') {
    rec.lastFailure = {
      message: String(raw.lastFailure.message || ''),
      submission_id: raw.lastFailure.submission_id ?? null,
      unconfirmed: submissionId(raw.lastFailure.unconfirmed),
      notice: raw.lastFailure.notice === true,
      text: typeof raw.lastFailure.text === 'string' ? raw.lastFailure.text : '',
    };
  }
  if (raw.incompatible && typeof raw.incompatible === 'object') {
    rec.incompatible = {
      reason: String(raw.incompatible.reason || ''),
      replacement: validTarget(raw.incompatible.replacement) ? targetOf(raw.incompatible.replacement) : null,
    };
  }
  if (validTarget(raw.adopted)) rec.adopted = targetOf(raw.adopted);
  // Older pages could leave an empty disabled peer record with no remaining
  // discard button after the last refused message was removed.
  if (isScopedPeer(target.id) && rec.incompatible && !rec.pending && !rec.draft && !rec.lastFailure) return null;
  return rec;
}

/** Map a prompt request result to a state transition for submission `id`. */
export function classifyPromptResult(result, id) {
  if (!result || !result.ok) {
    if (result && result.kind === 'http') {
      if (result.status === 409) {
        return { state: 'incompatible', message: HTTP_TARGET_CHANGED };
      }
      if (DEFINITE_HTTP.has(result.status)) return { state: 'failed', message: `Not sent: ${describeError(result)}` };
      if (result.status === 401) return { state: 'unknown', message: `${UNKNOWN_TEXT}. Your sign-in ended during sending.` };
    }
    return { state: 'unknown', message: `${UNKNOWN_TEXT}. ${describeError(result)}` };
  }
  const response = result.data && typeof result.data === 'object' ? result.data.response : null;
  if (!response || typeof response !== 'object' || typeof response.outcome !== 'string') {
    return { state: 'unknown', message: `${UNKNOWN_TEXT}. The reply could not be read.` };
  }
  const native = nativeMessage(response);
  if (response.submission_id !== id) {
    return { state: 'unknown', message: `${UNKNOWN_TEXT}. The reply did not match this submission.` };
  }
  const { outcome } = response;
  if (DELIVERED.has(outcome)) return { state: outcome, message: null, outcome };
  // Native names an earlier unconfirmed submission that caused the refusal.
  const unconfirmed = submissionId(response.unconfirmed_submission);
  const blocker = unconfirmed ? { unconfirmed } : {};
  if (outcome === 'rejected') return { state: 'failed', message: native || 'The agent rejected the prompt.', outcome, ...blocker };
  const notSent = response.prompt_delivery === 'not_sent';
  const started = response.prompt_delivery === 'started';
  if (TARGET_OUTCOMES.has(outcome) && !started) {
    return { state: 'incompatible', message: native || 'The agent changed or closed. This prompt was not sent to any replacement.', outcome };
  }
  if (notSent) return { state: 'failed', message: `Not sent: ${native || outcome.replace(/_/g, ' ')}`, outcome, ...blocker };
  return { state: 'unknown', message: `${UNKNOWN_TEXT}.${native ? ` ${native}` : ''}`, outcome };
}

/**
 * Map a discard-submission result for unconfirmed `id` to the next failure record:
 * a notice once native holds no such claim, otherwise a failure that still offers it.
 */
export function classifyDiscardResult(result, id) {
  const keep = (message) => ({ message, unconfirmed: id, notice: false });
  if (!result || !result.ok) return keep(`Not discarded: ${describeError(result)}`);
  const response = result.data && typeof result.data === 'object' ? result.data.response : null;
  if (!response || typeof response !== 'object' || typeof response.outcome !== 'string') {
    return keep('Not discarded: the reply could not be read.');
  }
  const native = nativeMessage(response);
  if (response.outcome === 'ok' && response.submission_id === id) return { message: DISCARDED_TEXT, unconfirmed: null, notice: true };
  if (response.outcome === 'status_unavailable') {
    return { message: native || 'The unconfirmed submission was already released. Send again when ready.', unconfirmed: null, notice: true };
  }
  return keep(native || `Not discarded: ${response.outcome.replace(/_/g, ' ')}`);
}

/** UI view of a record. */
export function recordView(rec) {
  if (!rec) return { state: 'idle' };
  if (rec.incompatible) return { state: 'incompatible', message: rec.incompatible.reason, replacement: rec.incompatible.replacement };
  if (rec.pending) return { state: rec.pending.state, message: rec.pending.message, submission_id: rec.pending.submission_id, text: rec.pending.text };
  if (rec.lastFailure?.notice) return { state: 'notice', message: rec.lastFailure.message };
  if (rec.lastFailure) {
    const { message, unconfirmed } = rec.lastFailure;
    return unconfirmed ? { state: 'failed', message, unconfirmed } : { state: 'failed', message };
  }
  return { state: 'idle' };
}

/**
 * What a record holds, whatever its conversation: a draft was never sent, so it did not
 * fail, and an attempt without a clear outcome may have arrived.
 */
function summarize(rec) {
  if (rec.pending) {
    if (rec.pending.state === 'sending' && !rec.incompatible) return 'sending';
    return rec.pending.not_sent ? 'unsent' : 'uncertain';
  }
  if (rec.lastFailure && (!rec.lastFailure.notice || rec.lastFailure.text)) return 'unsent';
  return rec.draft.trim() ? 'draft' : null;
}

/**
 * What to tell the user about a prompt to an agent that is not on screen, whose name is
 * `name`: { text, failed }, or null when there is nothing to say.
 */
export function outcomeNotice(classification, name) {
  const { state, message } = classification ?? {};
  if (state === 'steered') return { text: `${name}: ${STEERED_TEXT}`, failed: false };
  if (state === 'unknown') return { text: `${name}: ${message}`, failed: true };
  if (state !== 'failed' && state !== 'incompatible') return null;
  return { text: `${name}: not sent. ${message.replace(/^Not sent: /, '')}`, failed: true };
}

/** The lines of a text as a recorded prompt keeps them: no control characters or outer spaces. */
const textLines = (text) => String(text ?? '').split('\n')
  .map((line) => line.replace(/\s+/g, ' ').replace(/\p{C}/gu, '').trim()).filter(Boolean);

/**
 * The lines of `prompt` after `message`, or null when it does not hold those lines in a row.
 * A shortened prompt (`cut`) can end inside a message that it starts with.
 */
function linesAfter(prompt, message, cut) {
  if (!message.length || !prompt.length) return null;
  const start = prompt.findIndex((_, from) => message.every((line, i) => line === prompt[from + i]));
  if (start >= 0) return prompt.slice(start + message.length);
  const last = prompt.length - 1;
  const cutInside = cut && message.length > last && message[last].startsWith(prompt[last])
    && prompt.slice(0, last).every((line, i) => line === message[i]);
  return cutInside ? [] : null;
}

/**
 * The delivered `messages` (see `queued`) that none of the timeline's `prompts` shows. Both
 * are oldest first. A prompt counts only for a message whose text it holds: another one can
 * be an earlier message, or typed at the agent's terminal. An agent takes messages in order
 * and can take several as one prompt. So the messages before a match are taken too, and
 * those after it wait for a later prompt, which their new `seen` records.
 */
export function awaitingPrompt(messages, prompts) {
  let waiting = messages;
  for (const { revision, markdown, truncated } of prompts) {
    const isNew = (message) => message.seen && message.seen.prompt < revision;
    if (!waiting.some(isNew)) continue;
    let rest = textLines(truncated ? String(markdown ?? '').replace(/…$/, '') : markdown);
    let taken = 0;
    waiting.forEach((message, i) => {
      const after = isNew(message) ? linesAfter(rest, textLines(message.text), truncated) : null;
      if (!after) return;
      rest = after;
      taken = i + 1;
    });
    if (taken) waiting = waiting.slice(taken).map((message) => isNew(message) ? { ...message, seen: { ...message.seen, prompt: revision } } : message);
  }
  return waiting;
}

// randomUUID requires a secure context. A configured HTTP origin can still
// generate a v4 ID with getRandomValues, as the launch form does for its nonce.
function promptUuid() {
  if (crypto.randomUUID) return crypto.randomUUID();
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export function createSubmissions({ storage, api, uuid = promptUuid, now = () => Date.now() }) {
  const memory = new Map();
  const listeners = new Set();
  const persistErrors = new Map();
  // A null timestamp is only valid while the corresponding request is still pending.
  const lastSent = new Map();
  // Messages delivered but not in the timeline yet, for display only.
  const queued = new Map();
  const emit = (target, classification) => {
    for (const l of listeners) l(target, classification);
  };

  function write(rec) {
    const key = targetKey(rec.target);
    // Every other text in the box, an edit too, ends the Undo.
    if (rec.replaced && rec.replaced.text !== rec.draft) rec.replaced = null;
    memory.set(key, rec);
    const empty = !rec.draft && !rec.pending && !rec.incompatible && !rec.lastFailure;
    const result = empty ? storage.remove(key) : storage.set(key, JSON.stringify(rec));
    if (result.ok) persistErrors.delete(key);
    else persistErrors.set(key, result.error || 'denied');
    return result.ok;
  }

  function load(target) {
    const key = targetKey(target);
    if (memory.has(key)) return memory.get(key);
    const stored = storage.get(key);
    let rec = null;
    if (stored.ok && stored.value != null) {
      try {
        rec = normalize(JSON.parse(stored.value), target);
      } catch {
        rec = null;
      }
      if (!rec) storage.remove(key); // corrupt or foreign record
    }
    rec = rec || emptyRecord(target);
    memory.set(key, rec);
    if (stored.ok && stored.value != null && rec.pending) write(rec); // persist sending -> unknown
    if (!stored.ok) persistErrors.set(key, stored.error || 'denied');
    return rec;
  }

  function update(target, fn, classification) {
    const next = fn({ ...load(target) });
    write(next);
    emit(target, classification);
    return next;
  }

  async function dispatch(target, attempt, { retry = false, seen = null } = {}) {
    const { submission_id: id, text } = attempt;
    const key = targetKey(target);
    lastSent.set(key, { text, at: null });
    const result = await api.post('/api/agent/prompt', { agent: targetOf(target), submission_id: id, text });
    const current = load(target);
    // Discarded, retried or replaced meanwhile: a late reply cannot touch another attempt.
    if (!current.pending || current.pending.submission_id !== id) return { record: current, result, stale: true };
    // A snapshot miss on this retry does not resolve the earlier attempt, and neither
    // does a retry that was refused on its way to native.
    const c = retry && isScopedPeer(target.id) && result?.kind === 'http' &&
      result.status === 409 && result.code === 'target_changed'
      ? { state: 'unknown', message: UNKNOWN_TEXT, verificationLost: true }
      : retry && result?.kind === 'http' && DEFINITE_HTTP.has(result.status)
        ? { state: 'unknown', message: `${UNKNOWN_TEXT}. The retry was not sent: ${describeError(result)}` }
        : classifyPromptResult(result, id);
    if (!DELIVERED.has(c.state)) lastSent.delete(key);
    else if (lastSent.has(key)) lastSent.set(key, { text, at: now() });
    if (c.state === 'steered' || c.state === 'submitted') {
      queued.set(key, [...(queued.get(key) ?? []), { submission_id: id, text, seen, taken: c.state === 'submitted', at: performance.now() }]);
    }
    const record = update(target, (rec) => {
      if (DELIVERED.has(c.state)) {
        rec.pending = null;
        rec.lastFailure = keptFailure(rec.lastFailure);
        if (!rec.draft.trim() && !rec.lastFailure) {
          rec.incompatible = null;
          rec.adopted = null;
        }
        return rec;
      }
      takeBack(rec, rec.pending);
      if (c.state === 'failed') {
        rec.pending = null;
        rec.lastFailure = { message: c.message, submission_id: id, unconfirmed: c.unconfirmed ?? null, notice: false,
          text: joined(rec.lastFailure?.text, rec.draft === text ? '' : text) };
        return rec;
      }
      // The refusal of a retry says nothing about the attempt before it.
      rec.pending = { ...rec.pending, state: 'unknown', message: c.message, not_sent: c.state === 'incompatible' && !retry };
      if (c.state === 'incompatible') rec.incompatible = { reason: c.message, replacement: rec.incompatible?.replacement ?? null };
      return rec;
    }, current.incompatible && DELIVERED.has(c.state) ? undefined : c);
    return { record, result, classification: c };
  }

  return {
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    get(target) {
      return load(target);
    },
    view(target) {
      return recordView(load(target));
    },
    /**
     * What the Agents list marks for this agent: 'uncertain' when the outcome of a prompt
     * is not known, 'unsent' when one was not sent, 'sending', 'draft', or null. Records of earlier
     * conversations in the pane count until they are discarded or copied, because the
     * agent's page shows them. A peer's page does not.
     */
    summary(target) {
      const found = [load(target), ...(isScopedPeer(target.id) ? [] : this.staleRecords(target.id, target).filter((rec) => !rec.adopted))]
        .map(summarize);
      return ['uncertain', 'unsent', 'sending', 'draft'].find((state) => found.includes(state)) ?? null;
    },
    persistenceProblem(target) {
      return persistErrors.get(targetKey(target)) || null;
    },
    setDraft(target, text) {
      const draft = String(text);
      // Emptying the box ends the hold. A sentence that goes on with a space does not.
      const rec = update(target, (r) => ({ ...r, draft, moved: r.moved && (draft.trim() !== '' || !r.draft.trim()) }));
      return { ok: !persistErrors.has(targetKey(target)), record: rec };
    },
    /**
     * Put a past prompt in the box in place of the draft, which `undoReplace` brings back.
     * Trying one prompt after another keeps the user's own text.
     */
    replaceDraft(target, text) {
      return update(target, (r) => {
        const own = r.replaced?.draft ?? r.draft;
        return { ...r, draft: text, replaced: own.trim() && own !== text ? { draft: own, text } : null };
      });
    },
    undoReplace(target) {
      return update(target, (r) => r.replaced ? { ...r, draft: r.replaced.draft } : r);
    },
    /** Why Send is unavailable, or null. */
    sendProblem(target, { canPrompt = true, reason = null } = {}) {
      if (!validTarget(target)) return 'This agent has no complete identity.';
      if (!canPrompt) return reason || 'Prompting is unavailable for this agent.';
      const rec = load(target);
      if (rec.incompatible) return 'This draft belongs to a previous agent identity.';
      if (rec.pending) return rec.pending.state === 'sending' ? 'Sending…' : 'Retry or discard the previous message first.';
      return promptProblem(rec.draft);
    },
    /**
     * Send the draft. A `moved` draft is held until the user has been asked and sends
     * again (`confirmed`). `seen` is what the caller's timeline showed (see `queued`).
     */
    async send(target, { confirmed = false, seen = null, ...opts } = {}) {
      const problem = this.sendProblem(target, opts);
      if (problem) return { ok: false, reason: problem };
      const before = load(target);
      if (before.moved && !confirmed) return { ok: false, held: true, reason: MOVED_TEXT };
      const attempt = { submission_id: uuid(), text: before.draft, state: 'sending', attempts: 1, created_ms: now(), message: null, replaced: before.replaced };
      const rec = { ...before, draft: '', moved: false, pending: attempt, lastFailure: keptFailure(before.lastFailure) };
      if (!write(rec)) {
        // Never send without a durable safety record; keep the draft visible.
        memory.set(targetKey(target), before);
        emit(target);
        return { ok: false, reason: 'This browser could not save the prompt safety record, so sending is blocked. Copy your draft.', persistence: true };
      }
      emit(target);
      const out = await dispatch(target, attempt, { seen });
      return { ok: true, ...out };
    },
    /** Explicit retry of an uncertain attempt: same id, same frozen text, same target. */
    async retry(target, { seen = null } = {}) {
      const rec = load(target);
      if (!rec.pending || rec.pending.state !== 'unknown' || rec.incompatible) return { ok: false, reason: 'Nothing to retry.' };
      const attempt = { ...rec.pending, state: 'sending', attempts: rec.pending.attempts + 1, message: null,
        replaced: rec.draft === rec.pending.text ? rec.replaced : rec.pending.replaced };
      // The id is already durable; a failed state write is harmless.
      write({ ...rec, draft: rec.draft === attempt.text ? '' : rec.draft, pending: attempt });
      emit(target);
      const out = await dispatch(target, attempt, { retry: true, seen });
      return { ok: true, ...out };
    },
    /** Called only after Detail verifies the exact live ref. */
    restoreVerifiedRetry(target) {
      if (!isScopedPeer(target.id)) return;
      const rec = load(target);
      if (rec.pending?.state === 'unknown' && rec.incompatible?.reason === HTTP_TARGET_CHANGED &&
          !rec.incompatible.replacement) {
        update(target, (r) => ({ ...r, incompatible: null, pending: { ...r.pending, message: UNKNOWN_TEXT, not_sent: false } }));
      }
    },
    /**
     * Drop the attempt. The editable draft stays for the current identity, and takes
     * back an attempt still on its way if it is blank. A record for a replaced identity
     * cannot be sent anywhere, so it is removed, except for other text in the prompt box,
     * which the panel that offers this does not show.
     */
    discard(target) {
      return update(target, (r) => {
        if (r.incompatible) return { ...emptyRecord(target), draft: r.draft === r.pending?.text ? '' : r.draft, replaced: r.replaced };
        if (r.pending?.state === 'sending') takeBack(r, r.pending);
        return { ...r, pending: null, lastFailure: keptFailure(r.lastFailure), adopted: null };
      });
    },
    /** Drop a record shown while its agent is unavailable, with every text it shows. */
    discardSaved(target) {
      return update(target, () => emptyRecord(target));
    },
    /** As above for one text of a scoped peer: 'draft', 'attempt', 'shared' (both are one text) or 'refused'. */
    discardUnavailable(target, field) {
      const rec = load(target);
      if (field === 'refused') {
        return update(target, (r) => r.pending || r.draft ? { ...r, lastFailure: null } : emptyRecord(target));
      }
      if (field === 'draft') {
        if (rec.pending?.text === rec.draft) return rec;
        return update(target, (r) => r.pending || r.lastFailure?.text ? { ...r, draft: '', moved: false } : emptyRecord(target));
      }
      if (!rec.pending || rec.pending.state === 'sending') return rec;
      if (field === 'shared' && rec.pending.text !== rec.draft) return rec;
      return update(target, (r) => (field === 'shared' || !r.draft) && !r.lastFailure?.text
        ? emptyRecord(target)
        : { ...r, draft: field === 'shared' ? '' : r.draft, pending: null, lastFailure: keptFailure(r.lastFailure) });
    },
    /**
     * Explicit user decision after a retarget left this identity's record disabled:
     * keep every text as a fresh draft (a later Send generates a new id).
     */
    reopen(target) {
      return update(target, (r) => ({
        ...r,
        draft: savedText(r),
        pending: null,
        lastFailure: null,
        incompatible: null,
        adopted: null,
      }));
    },
    /**
     * Explicit user decision after a refusal named an unconfirmed submission: ask
     * native to release that claim. The draft stays; nothing is resent.
     */
    async discardUnconfirmed(target) {
      const rec = load(target);
      const id = rec.lastFailure?.unconfirmed;
      if (!id || rec.pending || rec.incompatible || !validTarget(target)) return { ok: false, reason: 'Nothing to discard.' };
      const result = await api.post('/api/agent/discard-submission', { agent: targetOf(target), submission_id: id });
      // Sent, dismissed or retargeted meanwhile: a late reply cannot touch the newer state.
      const current = load(target);
      if (current.lastFailure?.unconfirmed !== id || current.pending || current.incompatible) return { ok: true, result, stale: true };
      const next = classifyDiscardResult(result, id);
      const record = update(target, (r) => ({ ...r, lastFailure: { ...next, submission_id: r.lastFailure.submission_id, text: r.lastFailure.text } }));
      return { ok: true, result, record };
    },
    dismissFailure(target) {
      return update(target, (r) => ({ ...r, lastFailure: null }));
    },
    /** Explicit user decision: a refused text goes back into the box, before anything typed since. */
    restoreFailed(target) {
      return update(target, (r) => r.lastFailure?.text
        ? { ...r, draft: joined(r.lastFailure.text, r.draft), lastFailure: { ...r.lastFailure, text: '' } } : r);
    },
    /**
     * The pane started a new conversation while the user was typing: the draft moves with
     * it, whole. Its first send is held, unless this page's last send was a slash command
     * that is still on its way or recent enough to have started the conversation. Attempts stay with the old record: text typed
     * since a send is separate from it, but a draft beside an uncertain attempt can repeat it.
     * Subscribers are not told: the caller renders the new target next.
     */
    followDraft(oldTarget, newTarget) {
      if (oldTarget.id !== newTarget.id || oldTarget.kind !== newTarget.kind || isScopedPeer(oldTarget.id)
        || sameTarget(oldTarget, newTarget)) return false;
      const old = load(oldTarget);
      const attempt = old.pending;
      if (!old.draft.trim() || old.incompatible || (attempt && (attempt.state !== 'sending' || attempt.attempts > 1))) return false;
      const key = targetKey(oldTarget);
      const last = lastSent.get(key);
      const moved = !last?.text.startsWith('/') || (!attempt && (last.at === null || now() - last.at > COMMAND_FOLLOW_MS));
      const next = load(newTarget);
      if (next.draft.trim() || next.pending || next.incompatible || next.lastFailure?.text) return false;
      if (!write({ ...next, draft: old.draft, moved, replaced: old.replaced, lastFailure: keptFailure(old.lastFailure) })) {
        write(next);
        return false;
      }
      lastSent.delete(key);
      write({ ...old, draft: '', moved: false, lastFailure: null });
      return true;
    },
    /**
     * The draft could not follow while it was being typed, so the rest of the sentence
     * lands in the new conversation's blank box. Its first send is held too.
     */
    holdNext(oldTarget, newTarget) {
      const next = load(newTarget);
      if (load(oldTarget).draft.trim() && !next.draft.trim()) write({ ...next, moved: true });
    },
    /**
     * Delivered messages that the timeline may not show yet, as { submission_id, text, seen,
     * taken, at }, oldest first. `taken`: the agent has it, and a timeline read that starts
     * after `at` (performance.now()) shows it. Otherwise a working agent has not taken it up.
     */
    queued(target) {
      return queued.get(targetKey(target)) ?? [];
    },
    /** Replace the messages of `queued` with those that `remaining` returns for them. */
    settleQueued(target, remaining = () => []) {
      const rest = remaining(this.queued(target));
      if (rest.length) queued.set(targetKey(target), rest);
      else queued.delete(targetKey(target));
    },
    /** Disable a record whose target was replaced (retarget, 409, same-pane replacement). */
    markIncompatible(target, { replacement = null, reason }) {
      const rec = load(target);
      if (!savedText(rec)) return rec;
      if (rec.incompatible) return rec;
      return update(target, (r) => ({
        ...r,
        incompatible: { reason: reason || 'The agent identity changed.', replacement: replacement ? targetOf(replacement) : null },
      }));
    },
    /** Records for this pane id whose identity differs from `current`. */
    staleRecords(agentId, current) {
      const prefix = agentPrefix(agentId);
      const keys = new Set([...storage.keys(), ...memory.keys()].filter((k) => k.startsWith(prefix)));
      const out = [];
      for (const key of keys) {
        const parts = key.slice(KEYS.submissionPrefix.length).split('|');
        if (parts.length !== 3) continue;
        let target;
        try {
          target = { id: decodeURIComponent(parts[0]), kind: decodeURIComponent(parts[1]), session_id: decodeURIComponent(parts[2]) };
        } catch {
          continue;
        }
        if (!validTarget(target) || (current && sameTarget(target, current))) continue;
        const rec = load(target);
        if (savedText(rec) || (isScopedPeer(agentId) && rec.draft) || rec.incompatible) out.push(rec);
      }
      return out;
    },
    /**
     * Explicit user decision: start a draft for the replacement from the old text.
     * The original record is kept (marked adopted) until the user discards it.
     */
    adopt(oldTarget, newTarget) {
      const old = load(oldTarget);
      this.setDraft(newTarget, joined(savedText(old), load(newTarget).draft));
      // Only a past prompt that is the whole new draft can still be undone.
      if (old.replaced) update(newTarget, (r) => ({ ...r, replaced: r.replaced ?? old.replaced }));
      update(oldTarget, (r) => ({ ...r, adopted: targetOf(newTarget) }));
      return load(newTarget);
    },
  };
}
