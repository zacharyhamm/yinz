import { ageText, describeError, freshnessText } from '../api.js';
import { SiriContent } from './siri.js';
import { cx, html, useLayoutEffect, useRef, useState } from './ui.js';

function statusLabels(state, now) {
  if (!state || (state.loading && !state.data && !state.error)) return ['Connecting…', 'Connecting'];
  if (state.loading) return state.status === 'retrying' || state.status === 'offline'
    ? ['Retrying…', 'Retry…'] : ['Refreshing…', 'Sync…'];
  if (state.status === 'retrying') {
    const seconds = state.retryAfterAt ? Math.max(0, Math.ceil((state.retryAfterAt - now) / 1000)) : null;
    return [seconds ? `Retrying in ${seconds}s` : 'Retrying…', 'Retry'];
  }
  if (state.status === 'offline') return ['Offline', 'Offline'];
  if (state.status === 'error') return ['Agents error', 'Error'];
  if (state.paused) return [freshnessText(state, now), 'Paused'];
  return [freshnessText(state, now), 'OK'];
}

export function WorkbenchBar({ env, route, state, now, stale, refresh, waiting, nextWaiting, start, switchGroup }) {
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
      : restorePushFocus ? (busy ? refreshButton.current : pushButton.current)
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
    const onFocus = (event) => {
      if (!event.target.closest('.sheet')) return;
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
  const [status, shortStatus] = statusLabels(state, now);
  const age = state?.updatedAt == null ? 'Never updated' : `Last updated ${ageText(state.updatedAt, now)}`;
  const reason = state?.error && describeError(state.error).replace(/ Try again in \d+ s\.$/, '');
  const pushLabel = support ? 'Push unavailable' : busy ? 'Push…'
    : needsCheck ? 'Retry Push' : enabled ? 'Push: On' : 'Push: Off';
  const pushFeedback = pushDetails || (busy ? 'Checking notifications…' : '');
  return html`<header id="workbench-bar" class="workbench-bar" aria-label="Yinz commands">
    <h1 class="workbench-title" title=${env.config.title}>${env.config.title}</h1>
    ${session ? html`<span class="badge workbench-session" title=${session} aria-label=${`Serving session: ${session}`}>${session}</span>` : null}
    <button type="button" class=${cx('button workbench-status', stale && 'freshness-stale')} id="workbench-connection" ref=${metadataButton}
      aria-expanded=${String(open === 'metadata')}
      aria-controls=${open === 'metadata' ? 'workbench-metadata' : undefined} onClick=${() => toggle('metadata')}>
      <span class="workbench-full-label">${status}</span><span class="workbench-short-label">${shortStatus}</span><span class="visually-hidden"> · Agents status details</span>
    </button>
    ${open === 'metadata' ? html`<section id="workbench-metadata" class="workbench-popover workbench-metadata"
      aria-label="Agents status details" tabindex="0" ref=${metadata}>
      <p><strong>${env.config.title}</strong></p>
      ${session ? html`<p>Serving session: ${session}</p>` : null}
      <p>${status} · ${age}</p>
      ${reason ? html`<p>${reason}</p>` : null}
    </section>` : null}
    <button type="button" class="button workbench-refresh" id="list-refresh" ref=${refreshButton} aria-label="Refresh" title="Refresh" onClick=${() => refresh()}>
      <span class="workbench-full-label">Refresh</span><span class="workbench-short-label" aria-hidden="true">↻</span>
    </button>
    ${nextWaiting ? html`<button type="button" class="button need-count" id="list-next-waiting"
      aria-label=${`${waiting} need you. Next waiting agent`} title="Next waiting agent" onClick=${() => {
        if (open === 'metadata') dismiss(false);
        nextWaiting();
      }}>
      <span class="workbench-full-label">${waiting} need you · Next</span><span class="workbench-short-label">${waiting} · Next</span>
      <span class="workbench-compact-label">${waiting} →</span></button>`
      : waiting > 0 ? html`<span class="need-count">${waiting} need you</span>` : null}
    <button type="button" class="button button-primary" id="start-agent" disabled=${!start} aria-label="Start agent" title="Start agent"
      aria-haspopup="dialog" onClick=${start}><span class="workbench-full-label">+ Start agent</span><span class="workbench-short-label">+ Start</span>
      <span class="workbench-compact-label">Start</span><span class="workbench-icon-label" aria-hidden="true">+</span></button>
    ${switchGroup ? html`<button type="button" class="button" id="switch-group"
      aria-haspopup="dialog" onClick=${switchGroup}><span class="workbench-full-label">Switch group</span><span class="workbench-short-label">Groups</span></button>` : null}
    <div class="workbench-disclosure">
      <button type="button" class="button" id="workbench-push" ref=${pushButton} aria-disabled=${busy ? 'true' : undefined}
        aria-label=${busy ? 'Checking Push…' : !support && needsCheck ? pushLabel : undefined} aria-expanded=${support ? String(open === 'push') : undefined}
        aria-controls=${support && open === 'push' ? 'workbench-push-details' : undefined}
        aria-describedby="workbench-push-status" title=${pushFeedback}
        onClick=${support ? () => toggle('push') : togglePush}>${support
          ? html`<span class="workbench-full-label">${pushLabel}</span><span class="workbench-short-label">Push help</span>`
          : needsCheck && !busy ? html`<span class="workbench-full-label">${pushLabel}</span><span class="workbench-short-label">${pushLabel}</span>
            <span class="workbench-compact-label">Push ↻</span>` : pushLabel}</button>
      ${message ? html`<button type="button" class="button workbench-push-error" ref=${pushErrorButton}
        aria-label="Push error details" aria-expanded=${String(open === 'push')} aria-controls="workbench-push-details"
        title="Push error details" onClick=${() => toggle('push')}>!</button>` : null}
      ${open === 'push' ? html`<p id="workbench-push-details" class="workbench-popover" ref=${pushPanel}>${pushDetails}</p>` : null}
    </div>
    <span id="workbench-push-status" role="status" class="visually-hidden">${pushFeedback}</span>
    <div class="workbench-disclosure">
      <button type="button" class="button" id="workbench-siri" ref=${siriButton} aria-expanded=${String(open === 'siri')}
        aria-controls="workbench-siri-panel" onClick=${() => toggle('siri')}>
        <span class="workbench-full-label">Siri ▾</span><span class="workbench-short-label">Siri</span>
      </button>
      ${open === 'siri' ? html`<section id="workbench-siri-panel" class="workbench-popover" aria-label="Add to Siri" ref=${siri}>
        <${SiriContent} operation=${env.siri} keepFocus=${true} />
      </section>` : null}
    </div>
    ${logoutProgress
      ? html`<span id="workbench-logout-progress" ref=${progress} tabindex="-1">${logoutProgress}</span>`
      : html`<button type="button" class="button" id="logout" ref=${logoutButton} aria-label="Log out" title="Log out"
          onClick=${() => env.logout(false)}>
          <span class="workbench-logout-label">Log out</span>
          <svg class="workbench-icon-label" aria-hidden="true" width="20" height="20" viewBox="0 0 24 24"
            fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <path d="M10 4H4v16h6 M9 12h11 m-4-4 4 4-4 4" />
          </svg>
        </button>
        ${confirm ? html`<div class="workbench-confirm" role="group" aria-label="Revoke all?" ref=${confirmBox}>
          <span>Revoke all?</span>
          <button type="button" class="button button-danger" id="logout-all-confirm" onClick=${() => env.logout(true)}>Yes</button>
          <button type="button" class="button" ref=${cancel} onClick=${() => cancelConfirm(true)}>Cancel</button>
        </div>` : html`<button type="button" class="button" id="logout-all" ref=${logoutAll}
          onClick=${() => { dismiss(false); setConfirmRoute(route); }}>Log out all</button>`}`}
  </header>`;
}
