import { freshnessText } from '../api.js';
import { SiriContent } from './siri.js';
import { cx, html, useLayoutEffect, useRef, useState } from './ui.js';

function statusLabel(state, now, stale) {
  if (!state || (!state.data && state.loading && !stale)) return 'Connecting…';
  if (state.status === 'retrying') {
    const seconds = state.retryAfterAt ? Math.max(0, Math.ceil((state.retryAfterAt - now) / 1000)) : null;
    return seconds === null ? 'Retrying…' : `Retrying in ${seconds}s`;
  }
  if (state.status === 'offline') return 'Offline';
  if (state.status === 'error') return 'Agents error';
  return freshnessText(state, now);
}

export function WorkbenchBar({ env, route, state, now, stale, refresh, waiting, nextWaiting, start, switchGroup }) {
  const { enabled, busy, support, needsCheck, message, toggle: togglePush } = env.push;
  const pushDetails = support || message;
  const { logoutProgress } = env;
  const [disclosure, setDisclosure] = useState(null);
  const open = disclosure?.route === route &&
    (disclosure.name !== 'push' || pushDetails) &&
    (disclosure.name !== 'logout' || !logoutProgress) ? disclosure.name : null;
  const siri = useRef(null);
  const siriButton = useRef(null);
  const pushPanel = useRef(null);
  const pushErrorButton = useRef(null);
  const pushButton = useRef(null);
  const refreshButton = useRef(null);
  const logoutAll = useRef(null);
  const cancel = useRef(null);
  const progress = useRef(null);
  const returnFocus = useRef(null);
  const active = document.activeElement;
  const atPushDetails = (support ? pushButton.current : pushErrorButton.current) === active || pushPanel.current?.contains(active);
  const abandoned = !!disclosure && !open;
  const restoreAbandonedFocus = abandoned &&
    (siri.current?.contains(active) || cancel.current?.parentElement?.contains(active) || atPushDetails);
  const restorePushFocus = !pushDetails && atPushDetails;

  useLayoutEffect(() => {
    if (abandoned) setDisclosure(null);
    if ((restoreAbandonedFocus || restorePushFocus) && document.activeElement === document.body) {
      const name = restorePushFocus ? 'push' : disclosure.name;
      const target = name === 'push'
        ? pushErrorButton.current ?? (pushButton.current.disabled ? refreshButton.current : pushButton.current)
        : name === 'siri' ? siriButton.current : progress.current ?? logoutAll.current;
      target?.focus({ preventScroll: true });
    }
  }, [route, open, pushDetails, logoutProgress]);

  const pushOpener = support ? pushButton : pushErrorButton;
  function dismiss(restoreFocus) {
    if (restoreFocus) returnFocus.current = open === 'siri' ? siriButton : open === 'push' ? pushOpener : logoutAll;
    setDisclosure(null);
  }
  function toggle(name) {
    if (open === name) dismiss(true);
    else setDisclosure({ route, name });
  }
  useLayoutEffect(() => {
    if (!open) {
      returnFocus.current?.current?.focus({ preventScroll: true });
      returnFocus.current = null;
      return undefined;
    }
    const popover = open === 'siri' ? siri.current : pushPanel.current;
    const opener = open === 'siri' ? siriButton.current : pushOpener.current;
    if (open === 'siri') siri.current.querySelector('a').focus({ preventScroll: true });
    if (open === 'logout') cancel.current.focus({ preventScroll: true });
    const onKey = (event) => {
      if (event.key !== 'Escape' || event.defaultPrevented || document.body.classList.contains('scroll-locked')) return;
      const active = document.activeElement;
      const inside = active === document.body || (popover ?? cancel.current.parentElement).contains(active);
      event.preventDefault();
      dismiss(inside);
    };
    const onPointer = (event) => {
      if (popover && !popover.contains(event.target) && !opener.contains(event.target)) dismiss(false);
    };
    const onFocus = (event) => {
      if (event.target.closest('.sheet')) dismiss(false);
    };
    document.addEventListener('keydown', onKey);
    document.addEventListener('pointerdown', onPointer);
    document.addEventListener('focusin', onFocus);
    return () => {
      document.removeEventListener('keydown', onKey);
      document.removeEventListener('pointerdown', onPointer);
      document.removeEventListener('focusin', onFocus);
    };
  }, [open]);

  const session = state?.data?.session;
  const pushLabel = support ? 'Push unavailable' : busy ? 'Push…'
    : enabled === null ? 'Retry Push' : enabled ? 'Push: On' : 'Push: Off';
  const pushName = busy ? 'Checking Push…'
    : needsCheck && enabled !== null ? `${pushLabel}. Retry notification check` : undefined;
  const pushFeedback = pushDetails || (busy ? 'Checking notifications…' : '');
  return html`<header id="workbench-bar" class="workbench-bar" aria-label="Yinz commands">
    <h1 class="workbench-title" title=${env.config.title}>${env.config.title}</h1>
    ${session ? html`<span class="badge workbench-session" title=${session} aria-label=${`Serving session: ${session}`}>${session}</span>` : null}
    <span class=${cx('workbench-status', stale && 'freshness-stale')} id="workbench-connection"
      title=${freshnessText(state, now)} aria-describedby=${stale && state.error ? 'list-offline' : undefined}>${statusLabel(state, now, stale)}</span>
    <button type="button" class="button" id="list-refresh" ref=${refreshButton} onClick=${() => refresh()}>Refresh</button>
    ${nextWaiting ? html`<button type="button" class="button need-count" id="list-next-waiting"
      aria-label=${`${waiting} need you. Next waiting agent`} onClick=${nextWaiting}>
      <span class="workbench-full-label">${waiting} need you · Next</span><span class="workbench-short-label">${waiting} · Next</span></button>`
      : waiting > 0 ? html`<span class="need-count">${waiting} need you</span>` : null}
    <button type="button" class="button button-primary" id="start-agent" disabled=${!start} aria-label="Start agent"
      aria-haspopup="dialog" onClick=${start}><span class="workbench-full-label">+ Start agent</span><span class="workbench-short-label">+ Start</span></button>
    ${switchGroup ? html`<button type="button" class="button" id="switch-group" aria-label="Switch group"
      aria-haspopup="dialog" onClick=${switchGroup}><span class="workbench-full-label">Switch group</span><span class="workbench-short-label">Groups</span></button>` : null}
    <div class="workbench-disclosure">
      <button type="button" class="button" id="workbench-push" ref=${pushButton} disabled=${busy}
        aria-label=${pushName} aria-expanded=${support ? String(open === 'push') : undefined}
        aria-controls=${support && open === 'push' ? 'workbench-push-details' : undefined}
        aria-describedby="workbench-push-status" title=${pushFeedback}
        onClick=${support ? () => toggle('push') : togglePush}>${support
          ? html`<span class="workbench-full-label">${pushLabel}</span><span class="workbench-short-label">Push help</span>`
          : pushLabel}</button>
      ${message ? html`<button type="button" class="button workbench-push-error" ref=${pushErrorButton}
        aria-label="Push error details" aria-expanded=${String(open === 'push')} aria-controls="workbench-push-details"
        title="Push error details" onClick=${() => toggle('push')}>!</button>` : null}
      ${open === 'push' ? html`<p id="workbench-push-details" class="workbench-popover" ref=${pushPanel}>${pushDetails}</p>` : null}
    </div>
    <span id="workbench-push-status" role="status" class="visually-hidden">${pushFeedback}</span>
    <div class="workbench-disclosure">
      <button type="button" class="button" id="workbench-siri" ref=${siriButton} aria-expanded=${String(open === 'siri')}
        aria-controls="workbench-siri-panel" onClick=${() => toggle('siri')}>Siri ▾</button>
      ${open === 'siri' ? html`<section id="workbench-siri-panel" class="workbench-popover" aria-label="Add to Siri" ref=${siri}>
        <${SiriContent} operation=${env.siri} />
      </section>` : null}
    </div>
    ${logoutProgress
      ? html`<span id="workbench-logout-progress" ref=${progress} tabindex="-1">${logoutProgress}</span>`
      : html`<button type="button" class="button" id="logout" onClick=${() => env.logout(false)}>Log out</button>
        ${open === 'logout' ? html`<div class="workbench-confirm" role="group" aria-label="Revoke all?">
          <span>Revoke all?</span>
          <button type="button" class="button button-danger" id="logout-all-confirm" onClick=${() => env.logout(true)}>Yes</button>
          <button type="button" class="button" ref=${cancel} onClick=${() => dismiss(true)}>Cancel</button>
        </div>` : html`<button type="button" class="button" id="logout-all" ref=${logoutAll}
          onClick=${() => toggle('logout')}>Log out all</button>`}`}
  </header>`;
}
