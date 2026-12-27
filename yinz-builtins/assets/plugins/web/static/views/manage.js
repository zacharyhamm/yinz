// Management forms keep the submitted agent reference and destination incarnation pinned.
// Each renders as a modal sheet (phones and 720-1099 px) or, at 1100 px and
// wider, as a task panel in the Right Inspector; the owner picks the host.
import { Banner, FAILED, Loading, html, useEffect, useLayoutEffect, useRef, useState } from './ui.js';
import { KEYS, describeError } from '../api.js';
import { cardDetail, controlTarget, detailHash } from '../app-route.js';
import { sameTarget } from '../submission.js';
import { ConfirmSheet, Sheet } from './sheets.js';
import { focusPromptOnArrival } from './composer.js';

function validDestinations(data) {
  const id = (value) => Number.isSafeInteger(value) && value >= 0;
  return id(data?.current_group) && id(data.current_tab) && typeof data.allow_new_group === 'boolean'
    && Array.isArray(data.groups) && data.groups.every((group) =>
      id(group?.id) && typeof group.name === 'string' && Array.isArray(group.tabs)
      && group.tabs.every((tab) => id(tab?.id) && typeof tab.name === 'string'
        && typeof tab.incarnation === 'string' && tab.incarnation.length > 0));
}

export function validLaunchChoices(data) {
  const strings = (values) => Array.isArray(values) && values.every((value) => typeof value === 'string');
  return typeof data?.server_instance === 'string' && data.server_instance.trim().length > 0
    && typeof data.session === 'string' && data.session.length > 0
    && strings(data.providers) && strings(data.projects) && Array.isArray(data.worktrees)
    && data.worktrees.every((tree) => typeof tree?.path === 'string' && tree.path.length > 0
      && (tree.branch === null || typeof tree.branch === 'string'));
}

export function useChoices(key, load, validate) {
  const [result, setResult] = useState(null);
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    load(controller.signal).then((reply) => {
      if (controller.signal.aborted) return;
      setResult({ key, revision, reply: reply.ok && !validate(reply.data) ? { ok: false, kind: 'malformed' } : reply });
    });
    return () => controller.abort();
  }, [key, revision]);
  const reply = result?.key === key && result.revision === revision ? result.reply : null;
  return [reply, () => setRevision((n) => n + 1)];
}

function LoadStatus({ reply, retry }) {
  if (!reply) return html`<${Loading} label="Loading choices…" />`;
  if (reply.ok) return null;
  return html`<p class="error-text" role="alert">${describeError(reply)} <button type="button" class="link-button" onClick=${retry}>Retry</button></p>`;
}

/**
 * The submit lock of a management task. Its owner (AgentPages for Start,
 * DetailView for Move, Close and Dupe/Fork recovery) keeps it, so a host
 * remount (a sheet becoming an inspector panel) never releases a lock while a
 * request is in flight. `reset` starts the next task: it clears the error and
 * drops the error of a reply still in flight, so it never shows in a later
 * form. With `release`, the next task also stops waiting for that reply, as a
 * newly mounted sheet never did.
 */
export function useSubmitLock() {
  const held = useRef(null);
  const generation = useRef(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  async function run(submit) {
    if (held.current) return;
    const attempt = { generation: generation.current };
    held.current = attempt;
    setBusy(true);
    setError('');
    try {
      const reply = await submit();
      if (!reply.ok && generation.current === attempt.generation) setError(describeError(reply));
    } finally {
      if (held.current === attempt) {
        held.current = null;
        setBusy(false);
      }
    }
  }
  function reset({ release = false } = {}) {
    generation.current += 1;
    setError('');
    if (release && held.current) {
      held.current = null;
      setBusy(false);
    }
  }
  return { busy, error, run, reset, locked: () => held.current !== null };
}

/**
 * The shared form of the management tasks. host="sheet" renders today's modal
 * <Sheet>; host="panel" renders the bare form for an inspector task, wrapped
 * by the owner's `frame` when it supplies one. `message` is an error the owner
 * keeps outside the lock. Without `submit` the form only reports: it offers
 * Close and an optional `extraAction`. `onCancel` runs before `onClose` for the
 * Cancel button alone, not for the sheet's other ways to close. `progress` says what a
 * pressed submit button is doing, and `slow` why that can take long.
 */
function ActionForm({ id, title, host = 'sheet', frame, formRef, lock, message, onClose, onCancel, submit, label, progress, slow, disabled, danger, extraAction,
  fallbackFocusRef, children }) {
  const { busy } = lock;
  const error = lock.error || message;
  function onSubmit(event) {
    event.preventDefault();
    if (!submit || disabled || lock.locked()) return;
    lock.run(submit);
  }
  const dismiss = () => { if (!lock.locked()) onClose(); };
  const body = html`<form ref=${formRef} class="agent-form" onSubmit=${onSubmit}>
      <fieldset disabled=${busy}>${children}</fieldset>
      ${error ? html`<p class="error-text" role="alert">${error}</p>` : null}
      <div class="form-actions"><button type="button" class="button" disabled=${busy}
        onClick=${() => { if (!lock.locked()) { onCancel?.(); onClose(); } }}>${submit ? 'Cancel' : 'Close'}</button>
        ${submit ? html`<button type="submit" class=${danger ? 'button button-danger' : 'button button-primary'} disabled=${disabled || busy}
          aria-busy=${busy ? 'true' : null}>${label}</button>`
          : extraAction}
        <p class="form-status" role="status">${busy ? progress : null}${busy && slow ? html`<span class="form-slow"> ${slow}</span>` : null}</p></div>
    </form>`;
  if (host === 'panel') return frame ? frame(body) : body;
  return html`<${Sheet} id=${id} title=${title} onClose=${dismiss} fallbackFocusRef=${fallbackFocusRef}>${body}<//>`;
}

// Enabled form controls, for focus after a host change or an inline confirmation.
const CONTROLS = 'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled])';
const START_HOSTS = '#sheet-start, #task-start';

const pendingLaunchKey = 'yinz.web.v1.pending-launch';

export function savedLaunch(storage) {
  try {
    const saved = JSON.parse(storage.get(pendingLaunchKey).value);
    const { operation, body } = saved?.operation ? saved : { operation: 'launch', body: saved };
    if ((operation === 'dupe' || operation === 'fork') && typeof body?.submission_id === 'string'
        && ['id', 'kind', 'session_id'].every((key) => typeof body.agent?.[key] === 'string')
        && (operation === 'dupe' || typeof body.kind === 'string')) return { operation, body };
    if (operation === 'launch' && typeof body?.submission_id === 'string' && typeof body.kind === 'string'
        && typeof body.project === 'string' && (body.checkout?.type === 'new'
          ? typeof body.checkout.branch === 'string' : typeof body.checkout?.path === 'string')) {
      return { operation, body, suggested: saved.suggested === true };
    }
  } catch { /* No readable launch in this tab. */ }
  return null;
}

export function launchChoices(env, signal) {
  return env.api.get('/api/agent/launch-choices', { signal });
}

function newSubmissionId(serverInstance) {
  const nonce = Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, '0')).join('');
  return serverInstance + '.' + nonce;
}

// The submission is stored before its POST, so a lost reply stays recoverable.
function persistLaunch(env, submission) {
  return env.session.set(pendingLaunchKey, JSON.stringify(submission)).ok;
}

// Codes that say no agent was started. A 400 counts only for the first POST of
// a submission: when an older one is checked again, a newer server may refuse a
// body that had already launched.
function definiteRejection(reply, first) {
  return reply.code === 'launch_rejected' || (first && reply.status === 400 && reply.code === 'invalid');
}

// Remove the saved launch if it is still this submission. A newer one stays.
// Returns false when storage kept it, so Check launch must stay available.
function dropSubmission(env, submission) {
  if (savedLaunch(env.session)?.body.submission_id !== submission.body.submission_id) return true;
  return env.session.remove(pendingLaunchKey).ok;
}

// What the next Start form begins with ({ form, attempted, attemptedError }): a launch
// whose rejection arrived after its form was gone, or the fields of a form that went away
// without Cancel (no error). `form` is that form's ID. It lives in this page only.
let leftStart = null;

/**
 * The fields for the next Start form, and their rejection if there was one, once. A
 * saved launch is checked first.
 */
export function takeLeftStart(env) {
  if (savedLaunch(env.session)) return null;
  const left = leftStart;
  leftStart = null;
  return left;
}

/** The choices of the last confirmed start, or null. */
function lastStart(env) {
  for (const storage of [env.session, env.local]) {
    try {
      const last = JSON.parse(storage.get(KEYS.lastStart).value);
      if (typeof last?.kind === 'string' && typeof last.project === 'string') return last;
    } catch { /* Nothing readable is stored. */ }
  }
  return null;
}

// Kept as long as the sign-in: on the device only when it is remembered. Log out removes
// it. A new worktree's branch is not remembered: the next start needs its own.
function rememberStart(env, { kind, project, checkout }) {
  const storage = env.local.get(KEYS.token).value ? env.local : env.session;
  // An earlier sign-in can have ended without a Log out, leaving its choices behind.
  (storage === env.local ? env.session : env.local).remove(KEYS.lastStart);
  storage.set(KEYS.lastStart, JSON.stringify({ kind, project, ...(checkout.type === 'existing' ? { path: checkout.path } : {}) }));
}

const ACTION_NAMES = { launch: 'Start agent', dupe: 'Dupe', fork: 'Fork' };

// Open StartSheets. A form opened while a launch was in flight holds its saved
// submission, but the reply goes to whatever sent it.
const openForms = new Set();

// The rejection of a dropped submission, reported by a sender whose form is gone or
// that never had one: give it to the open form that holds the submission. Returns
// whether one took it, so the caller need not report it elsewhere.
function handOverRejection(submission, message) {
  return [...openForms].some((form) => form.current({ submission, message }));
}

function notStarted(submission, reply) {
  return `${ACTION_NAMES[submission.operation]} did not start. ${describeError(reply)}`;
}

const storageMessage = 'Allow session storage so this launch can be recovered.';

// A reply names the launched pane, or it is reported as malformed.
function launchReply(submission, r) {
  const { body } = submission;
  const kind = body.kind ?? body.agent.kind;
  if (r.ok && (typeof r.data?.pane_id !== 'string' || typeof r.data.session !== 'string' || r.data.kind !== kind)) {
    return { reply: { kind: 'malformed' }, launch: null };
  }
  if (!r.ok) return { reply: r, launch: null };
  return { reply: r, launch: { ...r.data, body, expiresAt: kind === 'muse' ? null : Date.now() + 60000 } };
}

/**
 * Dupe or fork an agent without a sheet. Any saved launch is returned for
 * recovery instead, and the submission is persisted before the request.
 * A definite rejection drops it again (`rejected`), and an open form that holds it
 * shows the error (`handedOver`). The caller decides whether the result still applies.
 */
export async function submitAgentLaunch(env, { operation, agent, kind, serverInstance }) {
  const saved = savedLaunch(env.session);
  if (saved) return { recover: saved };
  const submission = { operation, body: { submission_id: newSubmissionId(serverInstance), agent,
    ...(operation === 'fork' ? { kind } : {}) } };
  if (!persistLaunch(env, submission)) return { reply: { message: storageMessage }, launch: null };
  const r = await env.api.post('/api/agent/' + operation, submission.body);
  if (definiteRejection(r, true) && dropSubmission(env, submission)) {
    return { reply: r, launch: null, rejected: true, handedOver: handOverRejection(submission, notStarted(submission, r)) };
  }
  return launchReply(submission, r);
}

function submissionSummary({ operation, body }) {
  return operation === 'launch' ? `${body.kind} in ${body.project} · ${body.checkout.branch ?? body.checkout.path}`
    : `${operation === 'fork' ? 'Fork' : 'Dupe'} agent · ${body.kind ?? body.agent.kind}`;
}

// The Worktree field's value for a submitted checkout.
function attemptedCheckout({ checkout }) {
  return checkout.type === 'new' ? 'new' : checkout.path;
}

function worktreeLabel({ branch, path }) {
  return `${branch ?? 'Detached HEAD'} · ${path}`;
}

/**
 * Start, Check launch, and Dupe/Fork with a saved launch. It is the stateful
 * root of its slot at every width: `host` picks a modal sheet or an inspector
 * panel, so crossing 1100 px keeps its fields, pending launch and focused
 * control. `current` fences a reply: by default it applies only in the history
 * entry the form opened in; owners pass their own task fence.
 *
 * A definite rejection ({ submission, message }) drops the saved launch and
 * shows its error on the editable form. DetailView keeps it (`rejection`,
 * `onRejection`, which returns whether its task is still open), because
 * crossing 1100 px remounts this component there; AgentPages lets it live here.
 * `attempted` is a rejected Start body whose fields a new form starts with. If the
 * form that sent the launch is gone, an open form holding the same submission takes
 * the rejection over. One that finds no open form is a toast, and `takeLeftStart`
 * gives its fields and error (`attemptedError`) to the next Start form. The owner
 * drops that error on `onAttemptedDone`, when the user edits or submits the form.
 * Without `attempted`, a Start form begins with the last confirmed start's choices.
 *
 * Nothing is submitted without a press. `takeSubmit` returns true once, for the
 * press that opened this task.
 */
export function StartSheet({ env, groupKey, operation = 'launch', agent, host = 'sheet', frame, lock, current, formId, attempted: given,
  attemptedError, onAttemptedDone, rejection: ownerRejection, onRejection, takeSubmit, onEditStart, editDisabled, onUseActiveGroup, onClose, onLaunched, fallbackFocusRef }) {
  // A form that goes away and returns, as when a resize hides the list, keeps its edits.
  const [left] = useState(() => formId !== undefined && leftStart?.form === formId ? takeLeftStart(env) : null);
  const attempted = left?.attempted ?? given;
  const [leftError, setLeftError] = useState(left?.attemptedError);
  const endAttempt = () => {
    setLeftError(undefined);
    onAttemptedDone?.();
  };
  const mounted = useRef(true);
  useLayoutEffect(() => () => { mounted.current = false; }, []);
  const [localRejection, setLocalRejection] = useState(null);
  const rejection = onRejection ? ownerRejection : localRejection;
  const rejected = rejection?.submission;
  const [held, setPending] = useState(() => savedLaunch(env.session));
  // The reply can reach the owner after a remount read the saved launch.
  const pending = held && held.body.submission_id !== rejected?.body.submission_id ? held : null;
  // The submission this form is posting for the first time. Its form stays until the
  // reply: only an unclear one leaves something to check or forget.
  const firstPost = useRef(null);
  const [destinationClosed, setDestinationClosed] = useState(false);
  const [confirmForget, setConfirmForget] = useState(false);
  const [forgetError, setForgetError] = useState('');
  const [provider, setProvider] = useState(attempted?.kind ?? '');
  const [project, setProject] = useState(attempted?.project ?? '');
  const [checkout, setCheckout] = useState(attempted ? attemptedCheckout(attempted) : '');
  const [treeFilter, setTreeFilter] = useState(attempted?.treeFilter ?? '');
  const [branchInput, setBranchInput] = useState(attempted?.branchInput ?? attempted?.checkout.branch);
  const [suggested, setSuggested] = useState(attempted?.suggested ?? false);
  const initial = useRef(null);
  const [choices, retry] = useChoices(project, async (signal) => {
    if (!project) return launchChoices(env, signal);
    const reply = await env.api.get(`/api/agent/launch-choices?project=${encodeURIComponent(project)}`, { signal });
    // A restored project can disappear before the form has loaded any options.
    if (!reply.ok && !initial.current && !signal.aborted) {
      const all = await launchChoices(env, signal);
      if (all.ok && validLaunchChoices(all.data)) return { ...reply, alternatives: all.data };
    }
    return reply;
  }, validLaunchChoices);
  if (choices?.ok) initial.current = choices.data;
  else if (choices?.alternatives) initial.current = choices.alternatives;
  const projects = initial.current?.projects || [];
  const providers = initial.current?.providers || [];
  const trees = choices?.data?.worktrees || [];
  const query = treeFilter.trim().toLowerCase();
  const matches = query ? trees.filter((tree) => worktreeLabel(tree).toLowerCase().includes(query)) : trees;
  const exact = query && matches.some((tree) => {
    const path = tree.path.toLowerCase();
    return tree.branch?.toLowerCase() === query || path === query || path.split('/').pop() === query;
  });
  // Follow the filter until the user edits the branch, even if they clear it.
  const branch = branchInput ?? (exact ? '' : treeFilter.trim());
  const create = checkout === 'new';
  const existing = !create && matches.some((w) => w.path === checkout);
  const ready = choices?.ok && providers.includes(provider) && projects.includes(project)
    && (create ? !!branch.trim() : existing);
  const entry = useRef(window.history.state?.yinzIndex);
  const fence = current ?? (() => window.history.state?.yinzIndex === entry.current);
  const panel = host === 'panel';

  // The last start's choices apply one by one, once the loaded choices still offer
  // them, until the user picks something else.
  const recall = useRef(undefined);
  if (recall.current === undefined) recall.current = operation === 'launch' && !attempted && !held ? lastStart(env) : null;
  useLayoutEffect(() => {
    const last = recall.current;
    if (!last || !choices?.ok) return;
    if (!project) {
      if (providers.includes(last.kind)) setProvider(last.kind);
      if (projects.includes(last.project)) setProject(last.project);
      else recall.current = null;
      return;
    }
    recall.current = null;
    if (project === last.project && trees.some((tree) => tree.path === last.path)) setCheckout(last.path);
  }, [choices]);

  // A stray press outside the sheet, Escape or Back must not lose a filled form.
  // Cancel does discard it, and a sent launch is saved separately.
  const edited = useRef(operation === 'launch' && !!attempted);
  const leave = useRef(null);
  leave.current = () => {
    if (operation !== 'launch' || !edited.current || pending || lock.locked()) return;
    leftStart = { form: formId, attempted: { kind: provider, project, treeFilter, branchInput, suggested,
      checkout: create ? { type: 'new' } : { type: 'existing', path: checkout } } };
  };
  useLayoutEffect(() => () => leave.current(), []);

  // A host change replaces the focused control. Capture it while the old host
  // is still in the document; the layout effect below runs after the departed
  // host's own focus restore, so the same-named control wins.
  const lastHost = useRef(host);
  const hostFocus = useRef(null);
  if (lastHost.current !== host) {
    const active = document.activeElement;
    hostFocus.current = active?.closest?.(START_HOSTS) ? { name: active.getAttribute('name') } : null;
    lastHost.current = host;
  }
  useLayoutEffect(() => {
    const moved = hostFocus.current;
    hostFocus.current = null;
    if (!moved) return;
    const container = document.querySelector(START_HOSTS);
    const named = moved.name ? container?.querySelector(`[name="${moved.name}"]:not([disabled])`) : null;
    (named ?? container?.querySelector(CONTROLS))?.focus({ preventScroll: true });
  }, [host]);

  // A new rejection restores the attempted fields, refreshes the choices (and with
  // them the server instance of the next submission ID) and keeps focus in the form.
  const formRef = useRef(null);
  const applied = useRef(null);
  const focusRejected = useRef(false);
  const ownRejection = !!rejected && rejected.operation === operation && (!agent || sameTarget(rejected.body.agent, agent));
  const mountedWith = useRef(rejection);
  // Run before scheduling retry below so only the refreshed picker determines the scroll position.
  useLayoutEffect(() => {
    if (!focusRejected.current || lock.busy || !choices) return;
    focusRejected.current = false;
    const container = document.querySelector(START_HOSTS);
    const active = document.activeElement;
    if (active && active !== document.body && !container?.contains(active)) return;
    (container?.querySelector('[name="branch"]:not([disabled])') ?? formRef.current?.querySelector(CONTROLS))?.focus({ preventScroll: true });
    if (operation === 'launch') formRef.current?.querySelector(':scope > [role="alert"]')?.scrollIntoView({ block: 'nearest' });
  }, [choices, lock.busy]);
  useLayoutEffect(() => {
    if (!rejection || applied.current === rejection) return;
    applied.current = rejection;
    if (ownRejection) {
      const { body } = rejected;
      if (operation !== 'dupe') setProvider(body.kind);
      if (operation === 'launch') {
        setProject(body.project);
        setTreeFilter('');
        setCheckout(attemptedCheckout(body));
        setBranchInput(body.checkout.branch);
        setSuggested(!!rejected.suggested);
      }
    }
    if (mountedWith.current === rejection) return;
    focusRejected.current = true;
    retry();
  }, [rejection]);

  // The owner's one-shot submits a first Dupe as soon as it can. Taking it here,
  // just before the submit, means no refresh, Retry or remount submits again; a
  // saved launch discards it.
  const submittable = !!agent && !pending && !rejection && operation === 'dupe' && !!choices?.ok;
  useEffect(() => {
    if (pending) takeSubmit?.();
    else if (submittable && takeSubmit?.()) formRef.current?.requestSubmit();
  }, [!!pending, submittable]);

  // The panel's inline Forget confirmation moves focus in and back out.
  const forgetLink = useRef(null);
  const confirmBox = useRef(null);
  const focusAfter = useRef(null);
  useLayoutEffect(() => {
    const next = focusAfter.current;
    focusAfter.current = null;
    if (next === 'confirm') confirmBox.current?.querySelector('[data-autofocus]')?.focus({ preventScroll: true });
    else if (next === 'link') forgetLink.current?.focus({ preventScroll: true });
    else if (next === 'first') document.getElementById('task-start')?.querySelector(CONTROLS)?.focus({ preventScroll: true });
  });

  // Returns whether the form that should show the rejection is still open.
  function reject(value) {
    if (onRejection) return onRejection(value);
    if (!mounted.current || !fence()) return false;
    setLocalRejection(value);
    return true;
  }
  // Take over the rejection of the submission this form holds. `reset` also drops the
  // outcome of this form's own recheck, which can no longer say anything new.
  const takeOver = useRef(null);
  takeOver.current = (value) => {
    if (held?.body.submission_id !== value.submission.body.submission_id) return false;
    if (!pending) return true; // Its own recheck was rejected first.
    if (!reject(value)) return false;
    lock.reset();
    setConfirmForget(false);
    setForgetError('');
    return true;
  };
  useLayoutEffect(() => {
    openForms.add(takeOver);
    return () => { openForms.delete(takeOver); };
  }, []);
  async function launch() {
    firstPost.current = null;
    setForgetError('');
    endAttempt();
    let submission = pending || savedLaunch(env.session);
    const first = !submission;
    if (!pending && submission) {
      setPending(submission);
      reject(null);
      return { ok: true };
    }
    if (!submission) {
      const [session, group] = groupKey ? JSON.parse(groupKey) : [];
      const submission_id = newSubmissionId(choices.data.server_instance);
      const body = agent ? { submission_id, agent, ...(operation === 'fork' ? { kind: provider } : {}) }
        : { submission_id, kind: provider, project,
        // A null session is the one this server serves.
        ...(group != null && (session ?? choices.data.session) === choices.data.session ? { group } : {}),
        checkout: create ? { type: 'new', branch: branch.trim() } : { type: 'existing', path: checkout } };
      submission = { operation, body };
      // Remember how to edit a rejected suggestion without changing the POST body.
      if (create && (branchInput === undefined || suggested)) submission.suggested = true;
      if (!persistLaunch(env, submission)) return { message: storageMessage };
      leftStart = null; // Older than what this form just sent.
      firstPost.current = submission_id;
      setPending(submission);
      reject(null);
    }
    const { body } = submission;
    const r = await env.api.post('/api/agent/' + submission.operation, body);
    const { reply, launch } = launchReply(submission, r);
    if (launch && submission.operation === 'launch') rememberStart(env, body);
    // This comes before the mounted check: a remount while the POST was held
    // must still find the rejection, not the saved launch.
    if (definiteRejection(r, first) && dropSubmission(env, submission)) {
      if (!reject({ submission, message: describeError(r) })) {
        // The form is gone. Name the action, and keep its fields for the next form.
        const message = notStarted(submission, r);
        if (!handOverRejection(submission, message)) {
          if (submission.operation === 'launch') leftStart = { form: formId,
            attempted: { ...body, suggested: submission.suggested }, attemptedError: message };
          env.toast(message, FAILED);
        }
      }
      return { ok: true }; // The rejection carries the error, not the lock.
    }
    if (!mounted.current || !fence()) return r;
    setDestinationClosed(body.group != null && r.code === 'destination_closed');
    if (launch) onLaunched(launch);
    return reply;
  }
  function askForget() {
    lock.reset();
    setForgetError('');
    focusAfter.current = 'confirm';
    setConfirmForget(true);
  }
  function cancelForget() {
    focusAfter.current = 'link';
    setConfirmForget(false);
  }
  function forget(useActiveGroup = false) {
    if (!env.session.remove(pendingLaunchKey).ok) {
      focusAfter.current = panel ? 'link' : null;
      setForgetError('Could not remove the saved launch from this browser tab.');
      return;
    }
    setForgetError('');
    lock.reset();
    if (useActiveGroup) {
      onUseActiveGroup({ ...pending.body, suggested: pending.suggested });
      return;
    }
    if (agent) { onClose(); return; }
    // The confirmation's button leaves with the saved launch.
    if (panel) focusAfter.current = 'first';
    setDestinationClosed(false);
    setPending(null);
    retry();
  }
  function onConfirmKey(event) {
    if (event.key !== 'Escape') return;
    event.preventDefault();
    cancelForget();
  }
  const form = (props, children) => html`<${ActionForm} id="sheet-start" host=${host} frame=${frame} formRef=${formRef} lock=${lock}
    message=${rejection?.message ?? attemptedError ?? leftError}
    onClose=${onClose} onCancel=${() => { edited.current = false; }} fallbackFocusRef=${fallbackFocusRef} ...${props}>${children}<//>`;
  if (confirmForget && !panel) return html`<${ConfirmSheet} id="sheet-forget-launch" title="Forget launch?"
    message="The original agent may already be running. Starting again could create a second agent."
    confirmLabel="Forget launch" danger onConfirm=${forget} onClose=${() => setConfirmForget(false)} />`;
  const starting = lock.busy && !!pending && firstPost.current === pending.body.submission_id;
  if (pending && !starting) return form({ title: 'Start agent', label: 'Check launch', progress: 'Checking the launch…', submit: launch,
    disabled: panel && confirmForget }, html`
    <p>${submissionSummary(pending)}</p>
    ${destinationClosed && onUseActiveGroup ? html`<button type="button" class="button" onClick=${() => forget(true)}>Start in active group</button>` : null}
    ${panel && confirmForget ? html`<div role="group" id="task-forget-launch" class="forget-confirm"
      aria-labelledby="task-forget-launch-title" aria-describedby="task-forget-launch-message" ref=${confirmBox} onKeyDown=${onConfirmKey}>
      <p class="forget-confirm-title" id="task-forget-launch-title">Forget launch?</p>
      <p id="task-forget-launch-message">The original agent may already be running. Starting again could create a second agent.</p>
      <div class="forget-confirm-actions"><button type="button" class="button" data-autofocus onClick=${cancelForget}>Cancel</button>
        <button type="button" class="button button-danger" id="forget-launch-confirm"
          onClick=${() => { setConfirmForget(false); forget(); }}>Forget launch</button></div>
    </div>` : html`<button type="button" class="link-button" ref=${forgetLink} onClick=${askForget}>Forget launch</button>`}
    ${forgetError ? html`<p class="error-text" role="alert">${forgetError}</p>` : null}`);
  // A rejected launch that this agent's task did not ask for is only reported.
  if (agent && rejected && !ownRejection) return form({ title: 'Start agent',
    extraAction: rejected.operation === 'launch' && onEditStart ? html`<button type="button" class="button button-primary" id="edit-start-form"
      disabled=${editDisabled} onClick=${() => onEditStart({ ...rejected.body, suggested: rejected.suggested })}>Edit start form</button>` : null }, html`
    <p>${submissionSummary(rejected)}</p>`);
  if (agent) {
    const fork = operation === 'fork';
    const title = fork ? 'Fork agent' : 'Dupe agent';
    const alternatives = providers.filter((kind) => kind !== agent.kind);
    return form({ title, label: title, progress: fork ? 'Starting a fork…' : 'Starting a duplicate…', disabled: !choices?.ok || (fork && !alternatives.includes(provider)), submit: launch }, html`
      ${fork ? html`<label>Provider<select name="provider" required value=${provider} onChange=${(e) => setProvider(e.target.value)}>
        <option value="">${choices ? 'Choose a provider' : 'Loading providers…'}</option>${alternatives.map((p) => html`<option key=${p} value=${p}>${p}</option>`)}
      </select></label>` : null}
      <${LoadStatus} reply=${choices} retry=${retry} />`);
  }
  // An edit also ends a restored attempt's error.
  const edit = (set) => (e) => {
    recall.current = null;
    edited.current = true;
    endAttempt();
    set(e.target.value);
  };
  const noChoicesYet = !choices && !initial.current;
  return form({ title: 'Start agent', label: 'Start agent', progress: 'Starting the agent…',
    slow: create ? 'Creating the worktree can take a while.' : null, disabled: !ready, submit: launch }, html`
    <label>Provider<select name="provider" required data-autofocus value=${provider} onChange=${edit(setProvider)}>
      <option value="">${noChoicesYet ? 'Loading providers…' : 'Choose a provider'}</option>${providers.map((p) => html`<option key=${p} value=${p}>${p}</option>`)}
    </select></label>
    <label>Project<select name="project" required value=${project} onChange=${edit((value) => {
      setProject(value);
      setTreeFilter('');
      if (create && !projects.includes(project)) {
        setSuggested(branchInput === undefined || suggested);
        setBranchInput(branch);
      } else {
        setCheckout('');
        setBranchInput(undefined);
        setSuggested(false);
      }
    })}>
      <option value="">${noChoicesYet ? 'Loading projects…' : 'Choose a project'}</option>${projects.map((p) => html`<option key=${p} value=${p}>${p}</option>`)}
    </select></label>
    ${choices?.ok && !projects.length ? html`<p>Register a project in Yinz to start an agent.</p>` : null}
    ${project && choices?.ok ? html`<div class="worktree-picker">
      <label for="start-worktree">Worktree</label>
      <input type="search" name="worktree-filter" placeholder="Filter by branch or path" aria-label="Filter by branch or path"
        autocomplete="off" autocapitalize="off" spellcheck="false" value=${treeFilter} onInput=${edit((value) => {
          setTreeFilter(value);
          if (suggested) setBranchInput(undefined);
          if (!create) setCheckout('');
        })} onKeyDown=${(e) => {
          if (e.key === 'Enter' && !e.isComposing) {
            e.preventDefault();
            e.currentTarget.form.elements.worktree.focus();
          }
        }} />
      <select key=${query} id="start-worktree" name="worktree" required size=${Math.max(2, Math.min(4, matches.length + 1))}
        value=${checkout} onChange=${edit(setCheckout)} aria-describedby=${existing ? 'start-worktree-path' : null}>
        <option value="new">Create new worktree</option>
        ${matches.map((w) => html`<option key=${w.path} value=${w.path}>${worktreeLabel(w)}</option>`)}
        ${!matches.length ? html`<option disabled>No matching worktrees</option>` : null}
      </select>
      ${existing ? html`<p id="start-worktree-path">${checkout}</p>` : null}
    </div>` : null}
    ${create ? html`<label>Branch name<input name="branch" required value=${branch} onInput=${edit((value) => {
      setSuggested(false);
      setBranchInput(value);
    })} /></label>` : null}
    <${LoadStatus} reply=${choices} retry=${retry} />`);
}

/**
 * Waits for a launched agent to report its conversation, then opens it. Someone typing, in
 * a form or in the terminal, stays where they are and opens it from the banner instead.
 */
export function LaunchWait({ env, launched, data, onDone, setWaiting, bannerRef }) {
  const [visit] = useState(() => new AbortController());
  const entry = useRef(window.history.state?.yinzIndex);
  const verifying = useRef(false);
  const candidate = useRef(null);
  const expiry = useRef(null);
  const [ready, setReady] = useState(null); // the verified agent's address, once it waits for Open
  const { expiresAt } = launched;
  const expired = () => expiresAt !== null && Date.now() >= expiresAt;

  const ownsSubmission = () => savedLaunch(env.session)?.body.submission_id === launched.body.submission_id;

  function stop(message, tone) {
    visit.abort();
    onDone();
    if (message) env.toast(message, tone);
  }
  function open(href) {
    stop();
    env.pushHash(href);
    focusPromptOnArrival();
  }
  function dismiss(event) {
    // Dismiss leaves with the banner, so the focus it held goes to the page around it.
    const page = event.currentTarget.closest('.banner').contains(document.activeElement)
      ? event.currentTarget.closest('main') : null;
    stop();
    page?.focus({ preventScroll: true });
  }
  useLayoutEffect(() => {
    setWaiting(expiresAt === null ? 'normal' : 'fast');
    if (expiresAt !== null) expiry.current = setTimeout(
      () => stop('Still waiting for the conversation. Reopen Start agent to check this launch.', FAILED),
      expiresAt - Date.now());
    return () => {
      setWaiting(false);
      clearTimeout(expiry.current);
      visit.abort();
    };
  }, []);

  const rows = data?.session === launched.session ? data.agents.filter((row) =>
    row?.current_session === true && row.session === launched.session && row.pane_id === launched.pane_id) : [];
  const row = rows.length === 1 ? rows[0] : null;

  useLayoutEffect(() => {
    if (ready) return; // The saved launch is gone, and the agent is verified.
    if (!ownsSubmission()) {
      stop();
      return;
    }
    const agent = row && controlTarget(row, data.session);
    candidate.current = agent?.kind === launched.kind ? { agent, href: detailHash(cardDetail(row, data.session)) } : null;
    if (!candidate.current || verifying.current || visit.signal.aborted || expired()) return;
    const href = candidate.current.href;
    verifying.current = true;
    env.api.post('/api/agent/launch-status', { submission_id: launched.body.submission_id, agent },
      { signal: visit.signal }).then((reply) => {
      verifying.current = false;
      if (visit.signal.aborted || window.history.state?.yinzIndex !== entry.current
        || expired() || env.api.stale(reply)) return;
      if (!ownsSubmission()) {
        stop();
        return;
      }
      if (reply.code === 'target_changed') {
        stop(describeError(reply) + ' Reopen Start agent to check the saved launch.', FAILED);
        return;
      }
      if (!reply.ok || reply.data?.session !== launched.session || reply.data.pane_id !== launched.pane_id
        || !sameTarget(reply.data.agent, agent) || !sameTarget(agent, candidate.current?.agent)
        || href !== candidate.current.href) return;
      if (!env.session.remove(pendingLaunchKey).ok) {
        stop('Could not remove the saved launch from this browser tab.', FAILED);
        return;
      }
      if (document.activeElement?.closest('textarea, input, select')) {
        clearTimeout(expiry.current);
        setWaiting(false);
        setReady(href);
        return;
      }
      open(href);
    });
  }, [data]);

  const text = ready ? `The new ${launched.kind} agent in ${launched.pane_id} is ready.` : launched.kind === 'muse'
    ? `Send Muse its first prompt in the Yinz terminal ${launched.pane_id} (session ${launched.session}).`
    : `Waiting for ${launched.kind} in ${launched.pane_id} to report its conversation…`;
  // The top of a scrolled list, where this banner is, can be out of view of someone who
  // went on typing. After the list has revealed what it reveals.
  useEffect(() => {
    if (!bannerRef || visit.signal.aborted) return;
    const { left, top, width, height } = bannerRef.current.getBoundingClientRect();
    if (bannerRef.current.contains(document.elementFromPoint(left + width / 2, top + height / 2))) return;
    env.toast(ready ? `${text} Open it at the top of the Agents list.` : text);
  }, [ready]);

  // A mouse press on these buttons leaves the focus in the text being written.
  const keepFocus = (event) => event.preventDefault();
  return html`<${Banner} focusRef=${bannerRef} tone="info" actions=${html`
      ${ready ? html`<button type="button" class="button" onMouseDown=${keepFocus}
        onClick=${() => open(row ? detailHash(cardDetail(row, data.session)) : ready)}>Open</button>` : null}
      <button type="button" class="link-button" onMouseDown=${keepFocus} onClick=${dismiss}>Dismiss</button>`}>
    ${text}<//>`;
}

function named(item) {
  return `${item.name} (#${item.id})`;
}

export function agentLocation(live) {
  return [live.session, live.location?.group && named(live.location.group), live.location?.tab && named(live.location.tab), live.pane_id].filter(Boolean).join(' · ');
}

export function MoveSheet({ env, agent, live, host = 'sheet', lock, onClose, onMove, fallbackFocusRef }) {
  const [inventory, retry] = useChoices(agent.id, (signal) =>
    env.api.post('/api/agent/destinations', { agent }, { signal }), validDestinations);
  const [groupId, setGroup] = useState('');
  const [tabKey, setTab] = useState('');
  const [groupName, setGroupName] = useState('');
  const [tabName, setTabName] = useState('');
  const data = inventory?.data;
  const group = data?.groups.find((g) => String(g.id) === groupId);
  const tab = group?.tabs.find((t) => t.incarnation === tabKey);
  const newGroup = groupId === 'new' && data?.allow_new_group;
  const newTab = tabKey === 'new' && !!group;
  const ready = !!data && (newGroup || newTab || (tab && tab.id !== data.current_tab));
  async function move() {
    const destination = newGroup ? { type: 'new_group', name: groupName.trim(), tab_name: tabName.trim() }
      : newTab ? { type: 'new_tab', group: group.id, name: tabName.trim() }
      : { type: 'tab', group: group.id, tab: tab.id, incarnation: tab.incarnation };
    const onMoved = onMove();
    const r = await env.api.post('/api/agent/move', { agent, destination });
    if (r.ok && r.data?.ok !== true) return { kind: 'malformed' };
    if (r.ok) onMoved();
    return r;
  }
  return html`<${ActionForm} id="sheet-move" title="Move agent" label="Move agent" progress="Moving the agent…" host=${host} lock=${lock}
    onClose=${onClose} disabled=${!ready} submit=${move} fallbackFocusRef=${fallbackFocusRef}>
    <p>Current location · ${agentLocation(live)}</p>
    <${LoadStatus} reply=${inventory} retry=${retry} />
    ${data ? html`<label><span id="move-group-label">Group</span><select aria-labelledby="move-group-label" required value=${groupId} onChange=${(e) => { setGroup(e.target.value); setTab(''); }}>
      <option value="">Choose a group</option>${data.groups.map((g) => html`<option key=${g.id} value=${String(g.id)}>${named(g)}</option>`)}
      ${data.allow_new_group ? html`<option value="new">New group</option>` : null}
    </select></label>` : null}
    ${group ? html`<label><span id="move-tab-label">Tab</span><select aria-labelledby="move-tab-label" required value=${tabKey} onChange=${(e) => setTab(e.target.value)}>
      <option value="">Choose a tab</option>${group.tabs.map((t) => html`<option key=${t.incarnation} value=${t.incarnation}
        disabled=${t.id === data.current_tab}>${named(t)}${t.id === data.current_tab ? ' · current' : ''}</option>`)}
      <option value="new">New tab</option></select></label>` : null}
    ${newGroup ? html`<label>Group name (optional)<input value=${groupName} onInput=${(e) => setGroupName(e.target.value)} /></label>` : null}
    ${newGroup || newTab ? html`<label>Tab name (optional)<input value=${tabName} onInput=${(e) => setTabName(e.target.value)} /></label>` : null}
    ${data ? html`<button type="button" class="link-button" onClick=${retry}>Refresh destinations</button>` : null}
  <//>`;
}

export function CloseSheet({ env, agent, live, host = 'sheet', lock, onClose, onCloseSubmit, fallbackFocusRef }) {
  async function close() {
    const onClosed = onCloseSubmit();
    const r = await env.api.post('/api/agent/close', { agent });
    if (r.ok && r.data?.ok !== true) return { kind: 'malformed' };
    if (r.ok) onClosed(r.data);
    return r;
  }
  return html`<${ActionForm} id="sheet-close-agent" title="Close agent?" label="Close agent" progress="Closing the agent…" danger host=${host} lock=${lock}
    onClose=${onClose} submit=${close} fallbackFocusRef=${fallbackFocusRef}>
    <p>Close ${live.title || agent.kind} in ${agentLocation(live)}? Its archived conversation will remain available.</p>
  <//>`;
}
