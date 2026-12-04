import { describeError } from '../api.js';
import { html, useState, useLayoutEffect, useRef } from './ui.js';
import { Sheet } from './sheets.js';

export function pairingLink(origin, code) {
  const setup = JSON.stringify({ origin, code });
  return 'shortcuts://run-shortcut?name=' + encodeURIComponent('Talk to Yinz')
    + '&input=text&text=' + encodeURIComponent(setup);
}

// A dismissed view may still have a write in flight for this sign-in.
export function useSiriOperation(api) {
  const pending = useRef(false);
  const [busy, setBusy] = useState(false);
  return {
    busy,
    async configure(revoke) {
      if (pending.current) return null;
      pending.current = true;
      setBusy(true);
      try {
        return await api.post(revoke ? '/api/siri/revoke' : '/api/siri/code', {});
      } finally {
        pending.current = false;
        setBusy(false);
      }
    },
  };
}

export function SiriContent({ operation }) {
  const [link, setLink] = useState('');
  const [message, setMessage] = useState('');
  const mounted = useRef(true);
  useLayoutEffect(() => () => { mounted.current = false; }, []);

  async function configure(revoke) {
    const result = operation.configure(revoke);
    setLink('');
    setMessage('');
    const r = await result;
    if (!mounted.current || !r) return;
    if (!r.ok) { setMessage(describeError(r)); return; }
    if (revoke) { setMessage('Siri access revoked for this sign-in.'); return; }
    const code = r.data?.code;
    if (typeof code !== 'string' || !code.trim()) {
      setMessage(describeError({ kind: 'malformed' }));
      return;
    }
    setLink(pairingLink(location.origin, code));
    setMessage('Pairing link ready.');
  }

  return html`<p>Add Talk to Yinz in Shortcuts, then return here to pair this phone.</p>
    <a class="button button-primary" href="/static/talk-to-yinz.shortcut">Install Talk to Yinz</a>
    <button type="button" class="button" disabled=${operation.busy} onClick=${() => configure(false)}>${link ? 'Renew pairing link' : 'Create pairing link'}</button>
    ${link ? html`<p><a class="button" href=${link}>Pair this phone</a> This link expires in five minutes.</p>` : null}
    <p>Say “Siri, Talk to Yinz,” then “Find the waiting agents.”</p>
    <button type="button" class="link-button" disabled=${operation.busy} onClick=${() => configure(true)}>Revoke Siri access</button>
    <p role="status">${operation.busy ? 'Updating Siri access…' : message}</p>`;
}

export function SiriSetup({ operation, onClose }) {
  return html`<${Sheet} id="sheet-siri" title="Add to Siri" onClose=${onClose}>
    <${SiriContent} operation=${operation} />
  <//>`;
}
