import { html, useState, useLayoutEffect, useRef } from './ui.js';
import { createPush, PushPermissionError, pushSupport } from '../push.js';

export function useNotifications(api, visibility, desktopLayout) {
  const [client] = useState(() => createPush({ api }));
  const support = pushSupport();
  const [enabled, setEnabled] = useState(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState(null);
  const pending = useRef(false);
  const resumePending = useRef(false);
  const desktopVisible = () => desktopLayout.matches && !visibility.isHidden();

  async function run(action) {
    if (pending.current || support) return;
    pending.current = true;
    setBusy(true);
    if (action !== 'resume') setFailure(null);
    try {
      if (action === 'resume') {
        const { permission, subscribed } = await client.browserStatus();
        // Browser state can invalidate a confirmed subscription. Only a server
        // write can confirm it for this sign-in.
        if (!subscribed || permission !== 'granted') setEnabled((previous) => previous === true ? false : previous);
        setFailure((previous) => {
          if (previous?.action === 'resume') return null;
          if (permission === 'granted' && previous?.error instanceof PushPermissionError) return null;
          return previous;
        });
      } else if (action === 'sync') setEnabled(await client.sync());
      else {
        await client[action]();
        setEnabled(action === 'enable');
      }
    } catch (error) {
      if (action === 'resume') setFailure((previous) => previous ?? { action, error });
      else setFailure({ action, error });
    } finally {
      pending.current = false;
      const resume = resumePending.current;
      resumePending.current = false;
      if (resume && desktopVisible()) run('resume');
      else setBusy(false);
    }
  }
  const checkAction = failure?.action === 'resume' ? 'resume'
    : enabled === null || failure?.action === 'sync' ? 'sync' : null;
  const check = () => run(checkAction ?? 'sync');
  useLayoutEffect(() => {
    if (!support) {
      check();
      const resume = () => {
        if (desktopVisible()) run('resume');
      };
      const enterDesktop = () => {
        if (!desktopVisible()) return;
        // A check or mutation may have started in another tier. Re-read once it settles.
        if (pending.current) resumePending.current = true;
        else run('resume');
      };
      const unsubscribe = visibility.subscribe(resume);
      desktopLayout.addEventListener('change', enterDesktop);
      return () => {
        desktopLayout.removeEventListener('change', enterDesktop);
        unsubscribe();
      };
    }
    // Keep the app worker registered even when this browser cannot use Push.
    if (navigator.serviceWorker && window.isSecureContext) client.register().catch(() => {});
    return undefined;
  }, []);
  return {
    enabled, busy, support, needsCheck: checkAction !== null, message: failure?.error.message,
    check, toggle: () => run(checkAction ?? (enabled ? 'disable' : 'enable')),
  };
}

export function Notifications({ push }) {
  const { enabled, busy, support, needsCheck, message, toggle } = push;
  return html`<section aria-label="Session notifications">
    <p>${support || 'Receive notifications from all local Yinz sessions, including when this app is closed.'}</p>
    ${!support ? html`<button type="button" class="button" disabled=${busy} onClick=${toggle}>${busy ? 'Checking notifications…'
      : needsCheck ? 'Retry notification check' : enabled ? 'Disable notifications' : 'Enable notifications'}</button>` : null}
    <p role="status">${message || (enabled ? 'Notifications enabled for this device.' : '')}</p>
  </section>`;
}
