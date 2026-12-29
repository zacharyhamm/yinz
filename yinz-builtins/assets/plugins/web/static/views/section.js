// A registered plugin section: the app's chrome around a same-origin module.
// Below the desktop tier the page has a header with Back and the shared Menu;
// at desktop width it keeps the workbench command bar in section mode.
import { createSectionContext, createSectionHost, restoreScroll } from '../section-host.js';
import { Banner, Loading, cx, html, useEffect, useLayoutEffect, useRef, useState } from './ui.js';
import { ShellMenu } from './shell.js';
import { WorkbenchBar } from './topbar.js';

// The app's only non-literal import. Its URL always comes from the normalized
// section directory (a frozen same-origin plugin asset path), and CSP script-src 'self'
// still applies to it.
const importSection = (url) => import(url);
const modules = new Map();

// A renewed section can reuse the bootstrap module URL. Pin its files,
// including relative imports, to the registration from the same list read.
function registeredSection(section) {
  const module = section.module.replace('/static/plugins/', `/static/plugins/_/${section.registration}/`);
  return { ...section, module };
}

// A fresh keyed element isolates late DOM work after a selection change.
// Identical polling results keep the same element, focus and scroll position.
export function InspectorSection({ env, view }) {
  const mountPoint = useRef(null);
  const [status, setStatus] = useState('loading');
  useLayoutEffect(() => {
    const { section, path } = view;
    const host = createSectionHost({
      importModule: importSection, entry: 'mountInspector', makeElement: () => mountPoint.current,
      makeContext: controller => createSectionContext({ env, section, controller, inspector: view }),
      onState: state => setStatus(state.status),
    });
    host.open(registeredSection(section), path);
    return () => host.close();
  }, [view.key]);
  return html`<div class="inspector-section">
    ${status === 'loading' ? html`<${Loading} label=${`Loading ${view.label}…`} />` : null}
    ${status === 'error' ? html`<${Banner} tone="error">${view.label} could not be shown.<//>` : null}
    <div key="mount" class="section-mount" hidden=${status === 'error'} ref=${mountPoint}></div>
  </div>`;
}

// Controls that a tier change unmounts; focus inside one moves to its
// counterpart (same id) or to the section's main region.
const TIER_CHROME = '#section-header, #workbench-bar, #sheet-menu, #sheet-siri, #sheet-logout-all';

// At desktop width the section's main region scrolls; below it the document does.
export function sectionScrollPort() {
  return document.querySelector('.section-workbench > .section-main') ?? document.scrollingElement;
}

// The app records this per history entry, as it does the Agents list position.
export function visibleSectionPosition() {
  const view = document.querySelector('.section-view');
  return view ? { section: view.dataset.section, top: sectionScrollPort().scrollTop } : null;
}

// Restoring waits for the module's content to grow, and stops on user input.
const USER_INPUT = ['wheel', 'touchstart', 'pointerdown', 'keydown'];
function watchContent(element) {
  return (attempt, cancel) => {
    const observer = typeof ResizeObserver === 'function' && element ? new ResizeObserver(attempt) : null;
    observer?.observe(element);
    for (const type of USER_INPUT) window.addEventListener(type, cancel, { capture: true, passive: true });
    return () => {
      observer?.disconnect();
      for (const type of USER_INPUT) window.removeEventListener(type, cancel, { capture: true });
    };
  };
}

export function SectionPage({ env, route, section, renewed, tiers }) {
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
  const restoredNavigation = useRef(null);
  const cancelRestore = useRef(null);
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
      // A pending mount can return a cleanup after a subpath change. Keep
      // the scroll observer on the container and give each mount its own DOM.
      makeElement() {
        const element = document.createElement('div');
        mountPoint.current.replaceChildren(element);
        return element;
      },
      cache: modules,
      makeContext: (controller) => createSectionContext({ env: envRef.current, section, controller }),
      onState: setHostState,
    });
    host.current = instance;
    instance.open(renewed ? registeredSection(section) : section, routePath.current);
    return () => {
      instance.close();
      if (host.current === instance) host.current = null;
    };
  }, [section.id, section.module, section.registration]);

  useLayoutEffect(() => {
    host.current?.update(route.path);
  }, [route.path]);

  // Back or Forward to a section entry restores the offset it had when the
  // user left it, as the Agents list does. The module renders after mount, so
  // the restore follows its content until the offset is reachable.
  useLayoutEffect(() => {
    const { navigation } = route;
    if (!navigation || restoredNavigation.current === navigation) return;
    restoredNavigation.current = navigation;
    cancelRestore.current?.();
    cancelRestore.current = null;
    const saved = navigation.position;
    if (saved?.section !== section.id || !Number.isFinite(saved.top)) {
      // A cached module can fill the shared document before the list offset is clamped.
      if (navigation.pushed && navigation.from !== 'section') sectionScrollPort().scrollTop = 0;
      return;
    }
    cancelRestore.current = restoreScroll({ port: sectionScrollPort, top: saved.top, watch: watchContent(mountPoint.current) });
  }, [route, section.id]);
  useLayoutEffect(() => () => cancelRestore.current?.(), []);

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
      ${hostState.status === 'loading' ? html`<${Loading} class="loading-area" id="section-loading" label=${`Loading ${section.label}…`} />` : null}
      ${error ? html`<${Banner} id="section-error" tone="error" actions=${html`
          <button type="button" class="button" id="section-error-agents" onClick=${() => env.pushHash('#/')}>Back to Agents</button>
          <button type="button" class="button" id="section-error-reload" onClick=${() => window.location.reload()}>Reload</button>`}>
          ${section.label} could not be shown.${hostState.unloaded ? ' Its plugin may be reloading or stopped.' : ''}
        <//>` : null}
      <div key=${section.id} class="section-mount" id="section-mount" hidden=${error} ref=${mountPoint}></div>
    </main>
    <${ShellMenu} env=${env} current=${section.id} desktop=${desktop}
      menu=${menu} setMenu=${setMenu} siri=${siri} setSiri=${setSiri} confirmAll=${confirmAll} setConfirmAll=${setConfirmAll} />
  </div>`;
}
