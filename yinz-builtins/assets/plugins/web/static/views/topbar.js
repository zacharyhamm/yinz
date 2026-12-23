import { ageText, describeError, freshnessText } from '../api.js';
import { SectionNav } from './shell.js';
import { SiriContent } from './siri.js';
import { cx, html, useLayoutEffect, useRef, useState } from './ui.js';
import { Fragment } from '../vendor/preact.module.js';

// `requested` is a read the user asked for. Background polls run every few seconds,
// so naming each one would flicker: they keep the last label until they settle.
function statusLabels(state, now, requested) {
  if (!state || (state.loading && !state.data && !state.error)) return ['Connecting…', 'Connecting'];
  if (state.loading && state.status === 'retrying') return ['Retrying…', 'Retry…'];
  if (state.loading && requested) return state.status === 'offline' ? ['Retrying…', 'Retry…'] : ['Refreshing…', 'Sync…'];
  if (state.status === 'retrying') {
    const seconds = state.retryAfterAt ? Math.max(0, Math.ceil((state.retryAfterAt - now) / 1000)) : null;
    return [seconds ? `Retrying in ${seconds}s` : 'Retrying…', 'Retry'];
  }
  if (state.status === 'offline') return ['Offline', 'Offline'];
  if (state.status === 'error') return ['Agents error', 'Error'];
  if (state.paused) return [freshnessText(state, now), 'Paused'];
  return [freshnessText(state, now), 'OK'];
}

function CommandIcon({ path, className = 'workbench-tight-icon' }) {
  return html`<svg class=${className} aria-hidden="true" width="20" height="20" viewBox="0 0 24 24"
    fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
    <path d=${path} />
  </svg>`;
}

const refreshIcon = 'M20 4v6h-6M20 10a8 8 0 1 0 0 5';
const clockIcon = 'M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0ZM12 6v6l4 2';
const checkIcon = 'm5 12 4 4L19 6';
const alertIcon = 'M12 3 2 21h20L12 3Zm0 6v5m0 3v.1';
const bellIcon = 'M18 8a6 6 0 0 0-12 0c0 7-3 7-3 9h18c0-2-3-2-3-9M10 21h4';
// The smaller bell leaves room for a progress or retry mark.
const compactBell = 'M13 7a4 4 0 0 0-8 0c0 5-3 6-3 8h14c0-2-3-3-3-8M8 19h2';

// mode="section" is an explicit opt-in from SectionPage. The agents poller does
// not run on section pages, so that mode omits the agents-only controls. Never
// infer it from absent poller props: state starts null and start is routinely
// null on Agents pages.
// + Start agent opens the Start task in the Right Inspector (`startActive`
// while it is shown); activating it again moves focus into the task.
export function WorkbenchBar({ env, route, state, now, stale, refresh, waiting, nextWaiting, start, startActive = false, mode = 'agents', section }) {
  const agentsMode = mode !== 'section';
  const { enabled, busy, support, needsCheck, message, toggle: togglePush } = env.push;
  const pushDetails = support || (message && needsCheck && enabled !== null
    ? `Push was last confirmed ${enabled ? 'on' : 'off'}. ${message}` : message);
  const { logoutProgress } = env;
  const [disclosure, setDisclosure] = useState(null);
  const [confirmRoute, setConfirmRoute] = useState(null);
  const open = disclosure?.route === route &&
    (disclosure.name !== 'push' || pushDetails) ? disclosure.name : null;
  const confirm = confirmRoute === route && !logoutProgress;
  const metadata = useRef(null);
  const metadataButton = useRef(null);
  const siri = useRef(null);
  const siriButton = useRef(null);
  const pushPanel = useRef(null);
  const pushErrorButton = useRef(null);
  const pushButton = useRef(null);
  const refreshButton = useRef(null);
  const logoutButton = useRef(null);
  const logoutAll = useRef(null);
  const confirmBox = useRef(null);
  const cancel = useRef(null);
  const progress = useRef(null);
  const returnFocus = useRef(null);
  // A Refresh press shows its progress until that read, or the one it joined, settles.
  const [requested, setRequested] = useState(false);
  const mounted = useRef(true);
  useLayoutEffect(() => () => { mounted.current = false; }, []);
  function requestRefresh() {
    setRequested(true);
    Promise.resolve(refresh()).finally(() => { if (mounted.current) setRequested(false); });
  }
  const active = document.activeElement;
  const pushOpener = support ? pushButton : pushErrorButton;
  const panels = { metadata, siri, push: pushPanel };
  const openers = { metadata: metadataButton, siri: siriButton, push: pushOpener };
  const atPushDetails = pushOpener.current === active || pushPanel.current?.contains(active);
  const abandoned = !!disclosure && !open;
  const abandonConfirm = !!confirmRoute && !confirm;
  const restoreLogoutFocus = (abandonConfirm && confirmBox.current?.contains(active)) ||
    (logoutProgress && logoutButton.current === active);
  const restoreAbandonedFocus = abandoned && panels[disclosure.name].current?.contains(active);
  const restorePushFocus = !pushDetails && atPushDetails;

  useLayoutEffect(() => {
    if (abandoned) setDisclosure(null);
    if (abandonConfirm) setConfirmRoute(null);
    if (document.activeElement !== document.body) return;
    const target = restoreLogoutFocus ? progress.current ?? logoutAll.current
      : restorePushFocus ? (busy && agentsMode ? refreshButton.current : pushButton.current)
      : restoreAbandonedFocus ? openers[disclosure.name].current : null;
    target?.focus({ preventScroll: true });
  }, [route, open, pushDetails, confirm, logoutProgress]);

  function dismiss(restoreFocus) {
    if (restoreFocus) returnFocus.current = openers[open];
    setDisclosure(null);
  }
  function toggle(name) {
    if (name !== 'metadata') setConfirmRoute(null);
    if (open === name) dismiss(true);
    else setDisclosure({ route, name });
  }
  function cancelConfirm(restoreFocus) {
    if (restoreFocus) returnFocus.current = logoutAll;
    setConfirmRoute(null);
  }
  useLayoutEffect(() => {
    returnFocus.current?.current?.focus({ preventScroll: true });
    returnFocus.current = null;
  }, [open, confirm]);
  useLayoutEffect(() => {
    if (open !== 'siri') return;
    const panel = siri.current;
    const install = panel.querySelector('a');
    const link = install.getBoundingClientRect();
    // Reveal the link inside the disclosure while leaving the workbench panes alone.
    const top = panel.getBoundingClientRect().top + panel.clientTop;
    const bottom = top + panel.clientHeight;
    const focusMargin = 4;
    panel.scrollTop += Math.max(0, Math.min(link.top - top - focusMargin, link.bottom - bottom + focusMargin));
    install.focus({ preventScroll: true });
  }, [open]);
  useLayoutEffect(() => {
    if (confirm) cancel.current.focus({ preventScroll: true });
  }, [confirm]);
  useLayoutEffect(() => {
    if (!open && !confirm) return undefined;
    const popover = panels[open]?.current;
    const opener = openers[open]?.current;
    const onKey = (event) => {
      if (event.key !== 'Escape' || event.defaultPrevented || document.body.classList.contains('scroll-locked')) return;
      const active = document.activeElement;
      event.preventDefault();
      if (confirm && confirmBox.current.contains(active)) cancelConfirm(true);
      else if (open) dismiss(active === document.body || popover.contains(active) || opener === active);
      else cancelConfirm(active === document.body);
    };
    const onPointer = (event) => {
      if (popover && !popover.contains(event.target) && !opener.contains(event.target)) dismiss(false);
    };
    // Entering a modal sheet or an inspector task leaves the bar, as a click elsewhere does.
    const onFocus = (event) => {
      if (!event.target.closest('.sheet, .inspector-task')) return;
      dismiss(false);
      cancelConfirm(false);
    };
    document.addEventListener('keydown', onKey);
    document.addEventListener('pointerdown', onPointer);
    document.addEventListener('focusin', onFocus);
    return () => {
      document.removeEventListener('keydown', onKey);
      document.removeEventListener('pointerdown', onPointer);
      document.removeEventListener('focusin', onFocus);
    };
  }, [open, confirm]);

  const session = state?.data?.session;
  const [status, shortStatus] = statusLabels(state, now, requested);
  const age = state?.updatedAt == null ? 'Never updated' : `Last updated ${ageText(state.updatedAt, now)}`;
  const reason = state?.error && describeError(state.error).replace(/ Try again in \d+ s\.$/, '');
  const pushLabel = support ? 'Push unavailable' : busy ? 'Push…'
    : needsCheck ? 'Retry Push' : enabled ? 'Push: On' : 'Push: Off';
  const pushFeedback = pushDetails || (busy ? 'Checking notifications…' : '');
  const statusIcon = !state || (state.loading && (requested || !state.data)) || state.status === 'retrying' ? clockIcon
    : stale ? alertIcon : state?.paused ? 'M9 5v14m6-14v14' : checkIcon;
  const pushIcon = busy ? `${compactBell}M16 21h.1m3 0h.1m3 0h.1`
    : support ? alertIcon : needsCheck ? `${compactBell}M22 4v4h-4m4 0a4 4 0 0 0-6-4m6 4a4 4 0 0 1-6 3`
    : enabled ? bellIcon : `${bellIcon}M3 3l18 18`;
  return html`<header id="workbench-bar" class="workbench-bar" aria-label="Yinz commands">
    <h1 class="workbench-title" title=${env.config.title}>${env.config.title}</h1>
    <${SectionNav} env=${env} current=${agentsMode ? 'agents' : section} agentsHome=${agentsMode && route?.view === 'list'}
      className="workbench-sections" onNavigate=${() => dismiss(false)} />
    ${agentsMode ? html`<${Fragment}>
    ${session ? html`<span class="badge workbench-session" title=${session} aria-label=${`Serving session: ${session}`}>${session}</span>` : null}
    <button type="button" class=${cx('button workbench-status', stale && 'freshness-stale')} id="workbench-connection" ref=${metadataButton}
      aria-expanded=${String(open === 'metadata')} title=${status}
      aria-controls=${open === 'metadata' ? 'workbench-metadata' : undefined} onClick=${() => toggle('metadata')}>
      <span class="workbench-full-label workbench-tight-label">${status}</span><span class="workbench-short-label workbench-tight-label">${shortStatus}</span><span class="visually-hidden"> · Agents status details</span>
      <${CommandIcon} path=${statusIcon} />
    </button>
    ${open === 'metadata' ? html`<section id="workbench-metadata" class="workbench-popover workbench-metadata"
      aria-label="Agents status details" tabindex="0" ref=${metadata}>
      <p><strong>${env.config.title}</strong></p>
      ${session ? html`<p>Serving session: ${session}</p>` : null}
      <p>${status} · ${age}</p>
      ${waiting > 0 ? html`<p>${waiting} need you</p>` : null}
      ${reason ? html`<p>${reason}</p>` : null}
    </section>` : null}
    <button type="button" class="button workbench-refresh" id="list-refresh" ref=${refreshButton} aria-label="Refresh" title="Refresh" onClick=${requestRefresh}>
      <span class="workbench-full-label">Refresh</span><span class="workbench-short-label workbench-tight-label" aria-hidden="true">↻</span>
      <${CommandIcon} path=${refreshIcon} />
    </button>
    ${nextWaiting ? html`<button type="button" class="button need-count" id="list-next-waiting"
      aria-label=${`${waiting} need you. Next waiting agent`} title="Next waiting agent" onClick=${() => {
        if (open === 'metadata') dismiss(false);
        nextWaiting();
      }}>
      <span class="workbench-full-label">${waiting} need you · Next</span><span class="workbench-short-label">${waiting} · Next</span>
      <span class="workbench-compact-label workbench-tight-label">${waiting} →</span>
      <${CommandIcon} path="M4 12h15m-6-6 6 6-6 6" /><span class="workbench-tight-count" aria-hidden="true">${waiting}</span></button>`
      : waiting > 0 ? html`<span class="need-count workbench-passive-count">
        <span class="workbench-tight-label">${waiting} need you</span>
        <${CommandIcon} path=${alertIcon} /><span class="workbench-tight-count" aria-hidden="true">${waiting}</span>
      </span>` : null}
    <button type="button" class="button button-primary" id="start-agent" disabled=${!start} aria-label="Start agent" title="Start agent"
      aria-controls="detail-inspector" aria-expanded=${String(startActive)} onClick=${start}><span class="workbench-full-label">+ Start agent</span><span class="workbench-short-label">+ Start</span>
      <span class="workbench-compact-label">Start</span>
      <${CommandIcon} className="workbench-icon-label" path="M12 5v14M5 12h14" /></button>
    <//>` : null}
    <div class="workbench-disclosure">
      <button type="button" class="button" id="workbench-push" ref=${pushButton} aria-disabled=${busy ? 'true' : undefined}
        aria-label=${busy ? 'Checking Push…' : !support && needsCheck ? pushLabel : undefined} aria-expanded=${support ? String(open === 'push') : undefined}
        aria-controls=${support && open === 'push' ? 'workbench-push-details' : undefined}
        aria-describedby="workbench-push-status" title=${pushFeedback || pushLabel}
        onClick=${support ? () => toggle('push') : togglePush}>${support
          ? html`<span class="workbench-full-label">${pushLabel}</span><span class="workbench-short-label workbench-tight-label">Push help</span>`
          : needsCheck && !busy ? html`<span class="workbench-full-label">${pushLabel}</span><span class="workbench-short-label">${pushLabel}</span>
            <span class="workbench-compact-label workbench-tight-label">Push ↻</span>` : html`<span class="workbench-tight-label">${pushLabel}</span>`}
        <${CommandIcon} path=${pushIcon} /></button>
      ${message ? html`<button type="button" class="button workbench-push-error" ref=${pushErrorButton}
        aria-label="Push error details" aria-expanded=${String(open === 'push')} aria-controls="workbench-push-details"
        title="Push error details" onClick=${() => toggle('push')}><span class="workbench-tight-label">!</span>
        <${CommandIcon} path=${alertIcon} /></button>` : null}
      ${open === 'push' ? html`<p id="workbench-push-details" class="workbench-popover" ref=${pushPanel}>${pushDetails}</p>` : null}
    </div>
    <span id="workbench-push-status" role="status" class="visually-hidden">${pushFeedback}</span>
    <div class="workbench-disclosure">
      <button type="button" class="button" id="workbench-siri" ref=${siriButton} title="Siri" aria-expanded=${String(open === 'siri')}
        aria-controls="workbench-siri-panel" onClick=${() => toggle('siri')}>
        <span class="workbench-full-label">Siri ▾</span><span class="workbench-short-label workbench-tight-label">Siri</span>
        <${CommandIcon} path="M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3Zm-7 9a7 7 0 0 0 14 0m-7 7v3m-3 0h6" />
      </button>
      ${open === 'siri' ? html`<section id="workbench-siri-panel" class="workbench-popover" aria-label="Add to Siri" ref=${siri}>
        <${SiriContent} operation=${env.siri} keepFocus=${true} />
      </section>` : null}
    </div>
    ${logoutProgress
      ? html`<span id="workbench-logout-progress" ref=${progress} tabindex="-1" title=${logoutProgress}>
          <span class="workbench-tight-label">${logoutProgress}</span><${CommandIcon} path=${refreshIcon} />
        </span>`
      : html`<button type="button" class="button" id="logout" ref=${logoutButton} aria-label="Log out" title="Log out"
          onClick=${() => env.logout(false)}>
          <span class="workbench-logout-label">Log out</span>
          <${CommandIcon} className="workbench-icon-label" path="M10 4H4v16h6M9 12h11m-4-4 4 4-4 4" />
        </button>
        ${confirm ? html`<div class="workbench-confirm" role="group" aria-label="Revoke all?" ref=${confirmBox}>
          <span>Revoke all?</span>
          <button type="button" class="button button-danger" id="logout-all-confirm"
            onClick=${() => env.logout(true)}><span>Yes</span></button>
          <button type="button" class="button" ref=${cancel} onClick=${() => cancelConfirm(true)}><span>Cancel</span></button>
        </div>` : html`<button type="button" class="button" id="logout-all" ref=${logoutAll} title="Log out all"
          onClick=${() => { dismiss(false); setConfirmRoute(route); }}>
          <span class="workbench-logout-all-label">Log out all</span>
          <${CommandIcon} className="workbench-logout-all-icon" path="M7 3H3v14h4m6-12H9v16h4m2-8h7m-3-3 3 3-3 3" />
        </button>`}`}
  </header>`;
}
