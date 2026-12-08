// A registered plugin section: the app's chrome around a same-origin module.
// Below the desktop tier the page has a header with Back and the shared Menu;
// at desktop width it keeps the workbench command bar in section mode.
import { createSectionContext, createSectionHost } from '../section-host.js';
import { Banner, cx, html, useEffect, useLayoutEffect, useRef, useState } from './ui.js';
import { ShellMenu } from './shell.js';
import { WorkbenchBar } from './topbar.js';

// The app's only non-literal import. Its URL always comes from the normalized
// bootstrap (a frozen same-origin plugin asset path), and CSP script-src 'self'
// still applies to it.
const importSection = (url) => import(url);
const modules = new Map();

// Controls that a tier change unmounts; focus inside one moves to its
// counterpart (same id) or to the section's main region.
const TIER_CHROME = '#section-header, #workbench-bar, #sheet-menu, #sheet-siri, #sheet-logout-all';

export function SectionPage({ env, route, section, tiers }) {
  const [tier, setTier] = useState(tiers.current);
  const desktop = tier === 'desktop';
  const [menu, setMenu] = useState(false);
  const [siri, setSiri] = useState(false);
  const [confirmAll, setConfirmAll] = useState(false);
  const [hostState, setHostState] = useState({ status: 'loading' });
  const mountPoint = useRef(null);
  const main = useRef(null);
  const host = useRef(null);
  const pendingFocus = useRef(null);
  const handledNavigation = useRef(null);
  const shownSection = useRef(null);
  const routePath = useRef(route.path);
  routePath.current = route.path;
  // ctx reads the latest env: App rebuilds it on every render.
  const envRef = useRef(env);
  envRef.current = env;

  // Same reset as ListView: the desktop tier has no sheets.
  useLayoutEffect(() => {
    if (!desktop) return;
    setMenu(false);
    setSiri(false);
    setConfirmAll(false);
  }, [desktop]);

  useLayoutEffect(() => {
    const focus = pendingFocus.current;
    pendingFocus.current = null;
    if (focus && document.activeElement === document.body) {
      const target = (focus.id && document.getElementById(focus.id)) || main.current;
      target?.focus({ preventScroll: true });
    }
    return tiers.subscribe(() => {
      const next = tiers.current();
      if (next === tier) return;
      const active = document.activeElement;
      if (active?.closest(TIER_CHROME)) pendingFocus.current = { id: active.id };
      setTier(next);
    });
  }, [tier]);

  useLayoutEffect(() => {
    const instance = createSectionHost({
      importModule: importSection,
      element: mountPoint.current,
      cache: modules,
      makeContext: (controller) => createSectionContext({ env: envRef.current, section, controller }),
      onState: setHostState,
    });
    host.current = instance;
    instance.open(section, routePath.current);
    return () => {
      instance.close();
      if (host.current === instance) host.current = null;
    };
  }, [section.id, section.module]);

  useLayoutEffect(() => {
    host.current?.update(route.path);
  }, [route.path]);

  // Entering a section, or switching sections, unmounts the control that was
  // used, so focus moves to the section. Loads, reloads, replaced entries and
  // subpath changes leave focus alone.
  useLayoutEffect(() => {
    const previous = shownSection.current;
    shownSection.current = section.id;
    const { navigation } = route;
    if (!navigation || handledNavigation.current === navigation) return;
    handledNavigation.current = navigation;
    if (navigation.from === undefined) return;
    if (navigation.from === 'section' && previous === section.id) return;
    main.current?.focus({ preventScroll: true });
  }, [route, section.id]);

  useEffect(() => {
    document.title = `${section.label} · ${env.config.title}`;
  }, [section.label]);

  const back = () => {
    if (env.canGoBack()) window.history.back();
    else env.replaceHash('#/');
  };
  const error = hostState.status === 'error';
  return html`<div class=${cx('section-view', desktop && 'section-workbench')} data-section=${section.id}>
    ${desktop
      ? html`<${WorkbenchBar} key="bar" env=${env} route=${route} mode="section" section=${section.id} />`
      : html`<header key="header" class="app-header" id="section-header">
        <div class="header-row">
          <button type="button" class="icon-button" id="section-back" aria-label="Back" onClick=${back}>‹</button>
          <h1 class="header-title">${section.label}</h1>
          <button type="button" class="icon-button" id="menu-button" aria-label="Menu" aria-haspopup="dialog"
            onClick=${() => { env.push.check(); setMenu(true); }}>⋯</button>
        </div>
      </header>`}
    <main key="main" class="section-main" id="section-main" tabindex="-1" aria-label=${section.label} ref=${main}>
      ${hostState.status === 'loading' ? html`<p class="empty" id="section-loading" role="status">Loading…</p>` : null}
      ${error ? html`<${Banner} id="section-error" tone="error" actions=${html`
          <button type="button" class="button" id="section-error-agents" onClick=${() => env.pushHash('#/')}>Back to Agents</button>
          <button type="button" class="button" id="section-error-reload" onClick=${() => window.location.reload()}>Reload</button>`}>
          ${section.label} could not be shown.
        <//>` : null}
      <div key=${section.id} class="section-mount" id="section-mount" hidden=${error} ref=${mountPoint}></div>
    </main>
    <${ShellMenu} env=${env} current=${section.id} desktop=${desktop}
      menu=${menu} setMenu=${setMenu} siri=${siri} setSiri=${setSiri} confirmAll=${confirmAll} setConfirmAll=${setConfirmAll} />
  </div>`;
}
