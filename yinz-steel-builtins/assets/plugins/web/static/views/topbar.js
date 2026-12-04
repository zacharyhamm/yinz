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
  const [disclosure, setDisclosure] = useState(null);
  const open = disclosure?.route === route ? disclosure.name : null;
  const siri = useRef(null);
  const siriButton = useRef(null);
  const logoutAll = useRef(null);
  const cancel = useRef(null);
  const restoreAbandonedFocus = !open && disclosure &&
    (siri.current?.contains(document.activeElement) || cancel.current?.parentElement?.contains(document.activeElement));

  useLayoutEffect(() => {
    if (!disclosure || disclosure.route === route) return;
    setDisclosure(null);
    if (restoreAbandonedFocus && document.activeElement === document.body) {
      (disclosure.name === 'siri' ? siriButton : logoutAll).current?.focus({ preventScroll: true });
    }
  }, [route]);

  function dismiss(restoreFocus) {
    setDisclosure(null);
    if (restoreFocus) (open === 'siri' ? siriButton : logoutAll).current?.focus({ preventScroll: true });
  }
  function toggle(name) {
    if (open === name) dismiss(true);
    else setDisclosure({ route, name });
  }
  useLayoutEffect(() => {
    if (!open) return undefined;
    if (open === 'siri') siri.current.querySelector('a').focus({ preventScroll: true });
    else cancel.current.focus({ preventScroll: true });
    const onKey = (event) => {
      if (event.key !== 'Escape' || event.defaultPrevented || document.body.classList.contains('scroll-locked')) return;
      const active = document.activeElement;
      const inside = active === document.body || (open === 'siri' ? siri.current : cancel.current.parentElement).contains(active);
      event.preventDefault();
      dismiss(inside);
    };
    const onPointer = (event) => {
      if (open === 'siri' && !siri.current.contains(event.target) && !siriButton.current.contains(event.target)) dismiss(false);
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
  const { enabled, busy, support, needsCheck, message, toggle: togglePush } = env.push;
  const pushLabel = support ? 'Push unavailable' : busy && enabled === null ? 'Checking Push…'
    : enabled === null ? 'Retry Push check' : enabled ? 'Push: On' : 'Push: Off';
  const pushFeedback = support || message || (busy ? 'Checking notifications…' : '');
  const pushHint = message ? 'Push error' : busy && enabled !== null ? 'Checking…' : '';
  return html`<header id="workbench-bar" class="workbench-bar" aria-label="Yinz commands">
    <h1 class="workbench-title" title=${env.config.title}>${env.config.title}</h1>
    ${session ? html`<span class="badge workbench-session" title=${session} aria-label=${`Serving session: ${session}`}>${session}</span>` : null}
    <span class=${cx('workbench-status', stale && 'freshness-stale')} id="workbench-connection"
      title=${freshnessText(state, now)} aria-describedby=${stale && state.error ? 'list-offline' : undefined}>${statusLabel(state, now, stale)}</span>
    <button type="button" class="button" id="list-refresh" onClick=${() => refresh()}>Refresh</button>
    ${nextWaiting ? html`<button type="button" class="button need-count" id="list-next-waiting"
      aria-label=${`${waiting} need you. Next waiting agent`} onClick=${nextWaiting}>${waiting} need you · Next</button>`
      : waiting > 0 ? html`<span class="need-count">${waiting} need you</span>` : null}
    <button type="button" class="button button-primary" id="start-agent" disabled=${!start} aria-label="Start agent"
      aria-haspopup="dialog" onClick=${start}>+ Start agent</button>
    ${switchGroup ? html`<button type="button" class="button" id="switch-group" aria-haspopup="dialog" onClick=${switchGroup}>Switch group</button>` : null}
    <button type="button" class="button" id="workbench-push" disabled=${!!support || busy}
      aria-label=${needsCheck && enabled !== null && !busy ? `${pushLabel}. Retry notification check` : undefined}
      aria-describedby="workbench-push-status" title=${pushFeedback} onClick=${togglePush}>${pushLabel}</button>
    <span id="workbench-push-status" role="status" class=${pushHint ? 'workbench-push-hint' : 'visually-hidden'} title=${pushFeedback}>
      ${pushHint ? html`<span aria-hidden="true">${pushHint}</span>` : null}
      <span class="visually-hidden">${pushFeedback}</span>
    </span>
    <div class="workbench-siri">
      <button type="button" class="button" id="workbench-siri" ref=${siriButton} aria-expanded=${String(open === 'siri')}
        aria-controls="workbench-siri-panel" onClick=${() => toggle('siri')}>Siri ▾</button>
      ${open === 'siri' ? html`<section id="workbench-siri-panel" class="workbench-popover" aria-label="Add to Siri" ref=${siri}>
        <${SiriContent} operation=${env.siri} />
      </section>` : null}
    </div>
    <button type="button" class="button" id="logout" onClick=${() => env.logout(false)}>Log out</button>
    <button type="button" class="button" id="logout-all" ref=${logoutAll} aria-expanded=${String(open === 'logout')}
      onClick=${() => toggle('logout')}>Log out all</button>
    ${open === 'logout' ? html`<div class="workbench-confirm" role="group" aria-label="Revoke all?">
      <span>Revoke all?</span>
      <button type="button" class="button button-danger" id="logout-all-confirm" onClick=${() => env.logout(true)}>Yes</button>
      <button type="button" class="button" ref=${cancel} onClick=${() => dismiss(true)}>Cancel</button>
    </div>` : null}
  </header>`;
}
