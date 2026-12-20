// Navigation shared by Agents pages and plugin sections. Agents is the default
// destination and is listed first. With no registered sections nothing renders,
// so the default app keeps its markup and focus order.
import { sectionHash } from '../app-route.js';
import { Notifications } from './notifications.js';
import { SiriSetup } from './siri.js';
import { ConfirmSheet, Sheet } from './sheets.js';
import { cx, html, useLayoutEffect, useRef } from './ui.js';
import { Fragment } from '../vendor/preact.module.js';

/** `current` is 'agents' on Agents and Timeline pages, else the section id. */
export function SectionNav({ env, current, agentsHome, onNavigate = () => {}, className, buttonClass = 'button' }) {
  const sections = env.config.sections;
  const nav = useRef(null);
  useLayoutEffect(() => {
    // Keep the current entry visible in the desktop bar's scrolling strip.
    const node = nav.current?.querySelector('[aria-current="page"]');
    if (node && nav.current.scrollWidth > nav.current.clientWidth) {
      node.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    }
  }, [current, sections.length]);
  if (!sections.length) return null;
  function go(hash) {
    onNavigate();
    env.pushHash(hash);
  }
  return html`<nav class=${cx('section-nav', className)} aria-label="Sections" ref=${nav}>
    <button type="button" class=${cx(buttonClass, 'section-nav-item')} data-section-home=""
      aria-current=${current === 'agents' ? 'page' : null}
      onClick=${() => (agentsHome ? onNavigate() : go('#/'))}>Agents</button>
    ${sections.map((section) => html`<button type="button" key=${section.id} class=${cx(buttonClass, 'section-nav-item')}
      data-section-nav=${section.id} title=${section.label} aria-current=${current === section.id ? 'page' : null}
      onClick=${() => (current === section.id ? onNavigate() : go(sectionHash(section.id)))}>${section.label}</button>`)}
  </nav>`;
}

/**
 * The Menu sheet, Siri setup and sign-out confirmation used below the desktop
 * tier. It owns no state: the page passes its sheet flags and setters, so
 * ListView's focus guard and desktop reset keep seeing open sheets.
 */
export function ShellMenu({ env, current, agentsHome, desktop, menu, setMenu, siri, setSiri, confirmAll, setConfirmAll }) {
  return html`<${Fragment}>
    ${!desktop && menu ? html`<${Sheet} id="sheet-menu" title="Menu" onClose=${() => setMenu(false)}>
      <div class="menu-list">
        <${SectionNav} env=${env} current=${current} agentsHome=${agentsHome} buttonClass="button menu-item"
          className="menu-sections" onNavigate=${() => setMenu(false)} />
        <button type="button" class="button menu-item" onClick=${() => { setMenu(false); setSiri(true); }}>Add to Siri</button>
        <${Notifications} push=${env.push} />
        ${!env.logoutProgress ? html`
          <button type="button" class="button menu-item" id="logout" onClick=${() => { setMenu(false); env.logout(false); }}>Log out</button>
          <button type="button" class="button menu-item" id="logout-all" onClick=${() => { setMenu(false); setConfirmAll(true); }}>Log out everywhere</button>
        ` : null}
      </div>
    <//>` : null}
    ${!desktop && siri ? html`<${SiriSetup} operation=${env.siri} onClose=${() => setSiri(false)} />` : null}
    ${!desktop && confirmAll ? html`<${ConfirmSheet} id="sheet-logout-all" title="Log out everywhere?" danger=${true}
      message="Every signed-in device, including this one, will need the password again."
      confirmLabel="Log out everywhere" confirmId="logout-all-confirm" onClose=${() => setConfirmAll(false)} onConfirm=${() => env.logout(true)} />` : null}
  <//>`;
}
