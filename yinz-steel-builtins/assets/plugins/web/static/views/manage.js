// Management sheets keep the submitted agent reference and destination incarnation pinned.
import { Banner, html, useEffect, useLayoutEffect, useRef, useState } from './ui.js';
import { describeError } from '../api.js';
import { cardDetail, controlTarget, detailHash } from '../app-route.js';
import { sameTarget } from '../submission.js';
import { ConfirmSheet, Sheet } from './sheets.js';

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
  if (!reply) return html`<p role="status">Loading choices…</p>`;
  if (reply.ok) return null;
  return html`<p class="error-text" role="alert">${describeError(reply)} <button type="button" class="link-button" onClick=${retry}>Retry</button></p>`;
}

function ActionForm({ id, title, onClose, submit, label, disabled, danger, autoSubmit, fallbackFocusRef, children }) {
  const lock = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const form = useRef(null);
  useEffect(() => { if (autoSubmit && !disabled) form.current?.requestSubmit(); }, [autoSubmit, disabled]);
  async function onSubmit(event) {
    event.preventDefault();
    if (disabled || lock.current) return;
    lock.current = true;
    setBusy(true);
    setError('');
    try {
      const reply = await submit();
      if (!reply.ok) setError(describeError(reply));
    } finally {
      lock.current = false;
      setBusy(false);
    }
  }
  const dismiss = () => { if (!lock.current) onClose(); };
  return html`<${Sheet} id=${id} title=${title} onClose=${dismiss} fallbackFocusRef=${fallbackFocusRef}>
    <form ref=${form} class="agent-form" onSubmit=${onSubmit}>
      <fieldset disabled=${busy}>${children}</fieldset>
      ${error ? html`<p class="error-text" role="alert">${error}</p>` : null}
      <div class="form-actions"><button type="button" class="button" onClick=${dismiss} disabled=${busy}>Cancel</button>
        <button type="submit" class=${danger ? 'button button-danger' : 'button button-primary'} disabled=${disabled || busy}>${label}</button></div>
    </form>
  <//>`;
}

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
          ? typeof body.checkout.branch === 'string' : typeof body.checkout?.path === 'string')) return { operation, body };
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
 * The caller decides whether the result still applies.
 */
export async function submitAgentLaunch(env, { operation, agent, kind, serverInstance }) {
  const saved = savedLaunch(env.session);
  if (saved) return { recover: saved };
  const submission = { operation, body: { submission_id: newSubmissionId(serverInstance), agent,
    ...(operation === 'fork' ? { kind } : {}) } };
  if (!persistLaunch(env, submission)) return { reply: { message: storageMessage }, launch: null };
  const r = await env.api.post('/api/agent/' + operation, submission.body);
  return launchReply(submission, r);
}

export function StartSheet({ env, groupKey, operation = 'launch', agent, onUseActiveGroup, onClose, onLaunched, fallbackFocusRef }) {
  const mounted = useRef(true);
  useLayoutEffect(() => () => { mounted.current = false; }, []);
  const [pending, setPending] = useState(() => savedLaunch(env.session));
  const [destinationClosed, setDestinationClosed] = useState(false);
  const [confirmForget, setConfirmForget] = useState(false);
  const [forgetError, setForgetError] = useState('');
  const [provider, setProvider] = useState('');
  const [project, setProject] = useState('');
  const [checkout, setCheckout] = useState('');
  const [branch, setBranch] = useState('');
  const [choices, retry] = useChoices(project, (signal) => env.api.get(
    '/api/agent/launch-choices' + (project ? `?project=${encodeURIComponent(project)}` : ''), { signal }), validLaunchChoices);
  const initial = useRef(null);
  if (choices?.ok) initial.current = choices.data;
  const projects = initial.current?.projects || [];
  const providers = initial.current?.providers || [];
  const trees = choices?.data?.worktrees || [];
  const create = checkout === 'new';
  const ready = choices?.ok && providers.includes(provider) && projects.includes(project)
    && (create ? !!branch.trim() : trees.some((w) => w.path === checkout));
  const entry = useRef(window.history.state?.yinzIndex);
  async function launch() {
    setForgetError('');
    let submission = pending || savedLaunch(env.session);
    if (!pending && submission) {
      setPending(submission);
      return { ok: true };
    }
    if (!submission) {
      const [session, group] = groupKey ? JSON.parse(groupKey) : [];
      const submission_id = newSubmissionId(choices.data.server_instance);
      const body = agent ? { submission_id, agent, ...(operation === 'fork' ? { kind: provider } : {}) }
        : { submission_id, kind: provider, project,
        ...(group != null && session === choices.data.session ? { group } : {}),
        checkout: create ? { type: 'new', branch: branch.trim() } : { type: 'existing', path: checkout } };
      submission = { operation, body };
      if (!persistLaunch(env, submission)) return { message: storageMessage };
      setPending(submission);
    }
    const { body } = submission;
    const r = await env.api.post('/api/agent/' + submission.operation, body);
    if (!mounted.current || window.history.state?.yinzIndex !== entry.current) return r;
    setDestinationClosed(body.group != null && r.code === 'destination_closed');
    const { reply, launch } = launchReply(submission, r);
    if (launch) onLaunched(launch);
    return reply;
  }
  function forget(useActiveGroup = false) {
    if (!env.session.remove(pendingLaunchKey).ok) {
      setForgetError('Could not remove the saved launch from this browser tab.');
      return;
    }
    setForgetError('');
    if (useActiveGroup) {
      onUseActiveGroup(pending.body.group);
      return;
    }
    if (agent) { onClose(); return; }
    setDestinationClosed(false);
    setPending(null);
    retry();
  }
  if (confirmForget) return html`<${ConfirmSheet} id="sheet-forget-launch" title="Forget launch?"
    message="The original agent may already be running. Starting again could create a second agent."
    confirmLabel="Forget launch" danger onConfirm=${forget} onClose=${() => setConfirmForget(false)} />`;
  if (pending) return html`<${ActionForm} id="sheet-start" title="Start agent" label="Check launch" submit=${launch} onClose=${onClose} fallbackFocusRef=${fallbackFocusRef}>
    <p>${pending.operation === 'launch'
      ? `${pending.body.kind} in ${pending.body.project} · ${pending.body.checkout.branch ?? pending.body.checkout.path}`
      : `${pending.operation === 'fork' ? 'Fork' : 'Dupe'} agent · ${pending.body.kind ?? pending.body.agent.kind}`}</p>
    ${destinationClosed && onUseActiveGroup ? html`<button type="button" class="button" onClick=${() => forget(true)}>Start in active group</button>` : null}
    <button type="button" class="link-button" onClick=${() => setConfirmForget(true)}>Forget launch</button>
    ${forgetError ? html`<p class="error-text" role="alert">${forgetError}</p>` : null}
  <//>`;
  if (agent) {
    const fork = operation === 'fork';
    const title = fork ? 'Fork agent' : 'Dupe agent';
    const alternatives = providers.filter((kind) => kind !== agent.kind);
    return html`<${ActionForm} id="sheet-start" title=${title} label=${title} onClose=${onClose} fallbackFocusRef=${fallbackFocusRef}
      autoSubmit=${!fork} disabled=${!choices?.ok || (fork && !alternatives.includes(provider))} submit=${launch}>
      ${fork ? html`<label>Provider<select required value=${provider} onChange=${(e) => setProvider(e.target.value)}>
        <option value="">Choose a provider</option>${alternatives.map((p) => html`<option key=${p} value=${p}>${p}</option>`)}
      </select></label>` : null}
      <${LoadStatus} reply=${choices} retry=${retry} />
    <//>`;
  }
  return html`<${ActionForm} id="sheet-start" title="Start agent" label="Start agent" disabled=${!ready} submit=${launch} onClose=${onClose} fallbackFocusRef=${fallbackFocusRef}>
    <label>Provider<select required value=${provider} onChange=${(e) => setProvider(e.target.value)}>
      <option value="">Choose a provider</option>${providers.map((p) => html`<option key=${p} value=${p}>${p}</option>`)}
    </select></label>
    <label>Project<select required value=${project} onChange=${(e) => { setProject(e.target.value); setCheckout(''); }}>
      <option value="">Choose a project</option>${projects.map((p) => html`<option key=${p} value=${p}>${p}</option>`)}
    </select></label>
    ${choices?.ok && !projects.length ? html`<p>Register a project in Yinz to start an agent.</p>` : null}
    ${project && choices?.ok ? html`<label>Worktree<select required value=${checkout} onChange=${(e) => setCheckout(e.target.value)}>
      <option value="">Choose a worktree</option>
      ${trees.map((w) => html`<option key=${w.path} value=${w.path}>${w.branch ?? 'Detached HEAD'} · ${w.path}</option>`)}
      <option value="new">Create new worktree</option></select></label>` : null}
    ${create ? html`<label>Branch name<input required value=${branch} onInput=${(e) => setBranch(e.target.value)} /></label>` : null}
    <${LoadStatus} reply=${choices} retry=${retry} />
  <//>`;
}

export function LaunchWait({ env, launched, data, onDone, setWaiting, bannerRef }) {
  const [visit] = useState(() => new AbortController());
  const entry = useRef(window.history.state?.yinzIndex);
  const verifying = useRef(false);
  const candidate = useRef(null);
  const { expiresAt } = launched;
  const expired = () => expiresAt !== null && Date.now() >= expiresAt;

  const ownsSubmission = () => savedLaunch(env.session)?.body.submission_id === launched.body.submission_id;

  function stop(message) {
    visit.abort();
    onDone();
    if (message) env.toast(message);
  }
  useLayoutEffect(() => {
    setWaiting(expiresAt === null ? 'normal' : 'fast');
    const timer = expiresAt === null ? null : setTimeout(
      () => stop('Still waiting for the conversation. Reopen Start agent to check this launch.'),
      expiresAt - Date.now());
    return () => {
      setWaiting(false);
      if (timer !== null) clearTimeout(timer);
      visit.abort();
    };
  }, []);

  useLayoutEffect(() => {
    if (!ownsSubmission()) {
      stop();
      return;
    }
    const rows = data?.session === launched.session ? data.agents.filter((row) =>
      row?.current_session === true && row.session === launched.session && row.pane_id === launched.pane_id) : [];
    const row = rows.length === 1 ? rows[0] : null;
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
        stop(describeError(reply) + ' Reopen Start agent to check the saved launch.');
        return;
      }
      if (!reply.ok || reply.data?.session !== launched.session || reply.data.pane_id !== launched.pane_id
        || !sameTarget(reply.data.agent, agent) || !sameTarget(agent, candidate.current?.agent)
        || href !== candidate.current.href) return;
      if (!env.session.remove(pendingLaunchKey).ok) {
        stop('Could not remove the saved launch from this browser tab.');
        return;
      }
      stop();
      env.pushHash(href);
    });
  }, [data]);

  return html`<${Banner} focusRef=${bannerRef} tone="info" actions=${html`<button type="button" class="link-button" onClick=${() => stop()}>Dismiss</button>`}>
    ${launched.kind === 'muse'
      ? `Send Muse its first prompt in the Yinz terminal ${launched.pane_id} (session ${launched.session}).`
      : `Waiting for ${launched.kind} in ${launched.pane_id} to report its conversation…`}<//>`;
}

function named(item) {
  return `${item.name} (#${item.id})`;
}

export function agentLocation(live) {
  return [live.session, live.location?.group && named(live.location.group), live.location?.tab && named(live.location.tab), live.pane_id].filter(Boolean).join(' · ');
}

export function MoveSheet({ env, agent, live, onClose, onMove, fallbackFocusRef }) {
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
  return html`<${ActionForm} id="sheet-move" title="Move agent" label="Move agent" onClose=${onClose} disabled=${!ready} submit=${move}
    fallbackFocusRef=${fallbackFocusRef}>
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

export function CloseSheet({ env, agent, live, onClose, onCloseSubmit, fallbackFocusRef }) {
  async function close() {
    const onClosed = onCloseSubmit();
    const r = await env.api.post('/api/agent/close', { agent });
    if (r.ok && r.data?.ok !== true) return { kind: 'malformed' };
    if (r.ok) onClosed(r.data);
    return r;
  }
  return html`<${ActionForm} id="sheet-close-agent" title="Close agent?" label="Close agent" danger onClose=${onClose} submit=${close}
    fallbackFocusRef=${fallbackFocusRef}>
    <p>Close ${live.title || agent.kind} in ${agentLocation(live)}? Its archived conversation will remain available.</p>
  <//>`;
}
