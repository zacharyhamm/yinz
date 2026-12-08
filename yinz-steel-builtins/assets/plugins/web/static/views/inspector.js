// Right Inspector (720 px and wider): a tabbed panel beside the agent detail.
// At 1100 px and wider it is the workbench's third column; at 720-1099 px it is
// a non-modal drawer over the detail page. The open state belongs to AgentPages
// (app.js) so it survives agent switches; this module owns focus and dismissal.
//
// Tabs are entries of the `tabs` array ({ id, label, render, indicator }):
// Info, Reader, Keys and Prompts. DetailView owns the selection, so the
// Timeline, the action toolbar, Term and the Composer can open a tab.
import { html, useLayoutEffect, useRef, cx } from './ui.js';

const TOGGLE_ID = 'inspector-toggle';
const INSPECTOR_ID = 'detail-inspector';

export function InspectorToggle({ open, onToggle }) {
  const label = open ? 'Hide inspector' : 'Show inspector';
  return html`<button type="button" class="icon-button inspector-toggle" id=${TOGGLE_ID}
    aria-label=${label} title=${label} aria-expanded=${String(open)} aria-controls=${INSPECTOR_ID} onClick=${onToggle}>
    <svg aria-hidden="true" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor"
      stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
      <path d="M3 4h18v16H3zM15 4v16M17.5 8h1m-1 3h1" />
    </svg>
  </button>`;
}

/** Move focus to the inspector's active tab. */
export function focusInspector() {
  document.querySelector(`#${INSPECTOR_ID} [role="tab"][aria-selected="true"]`)?.focus({ preventScroll: true });
}

/**
 * The open column follows the whole detail page in tab order, so the header
 * offers a direct way into it. It stays invisible until it holds focus.
 */
export function InspectorSkip() {
  return html`<button type="button" class="button inspector-skip" id="inspector-skip" onClick=${focusInspector}>Go to inspector</button>`;
}

function refocusToggle() {
  const active = document.activeElement;
  if (active && active !== document.body) return;
  document.getElementById(TOGGLE_ID)?.focus({ preventScroll: true });
}

/** Whether focus is inside: removing a focused node fires no focusout, so it stays set. */
function useFocusWithin(ref) {
  const within = useRef(false);
  const onFocusIn = () => { within.current = true; };
  const onFocusOut = (event) => {
    if (event.relatedTarget && !ref.current?.contains(event.relatedTarget)) within.current = false;
  };
  return { within, onFocusIn, onFocusOut };
}

/** Modal sheets sit above the drawer and return focus into it when they close. */
function inSheet(target) {
  return !!target?.closest?.('.sheet-layer');
}

const MODIFIER_KEYS = new Set(['Alt', 'AltGraph', 'Control', 'Meta', 'Shift', 'CapsLock', 'OS']);

/**
 * `mode` is 'column' or 'drawer'. `focusRequest` is set by user-initiated
 * opens (the toggle and the tab openers): `true` moves focus to the active
 * tab, an element id moves it to that element inside the panel. It is honored
 * whether or not the inspector was already open, and `consumeFocus` clears it
 * so a later render or remount never replays it. Automatic opens (a
 * tab=details entry, the roomy default) never move focus.
 */
export function Inspector({ mode, open, focusRequest, consumeFocus, setOpen, tabs, selected, onSelect, onClick }) {
  const aside = useRef(null);
  const active = tabs.find((tab) => tab.id === selected) ?? tabs[0];
  const drawer = mode === 'drawer';
  const wasOpen = useRef(open);
  const focus = useFocusWithin(aside);
  const close = useRef(null);
  close.current = () => setOpen(false);

  useLayoutEffect(() => {
    const was = wasOpen.current;
    wasOpen.current = open;
    if (open && focusRequest) {
      consumeFocus();
      const wanted = typeof focusRequest === 'string' ? document.getElementById(focusRequest) : null;
      const target = wanted && aside.current.contains(wanted) ? wanted : document.getElementById(`inspector-tab-${active.id}`);
      target?.focus({ preventScroll: true });
    }
    // The closed inspector renders no content, so focus inside it falls to body.
    // Focus lost elsewhere (a tier change) belongs to app.js.
    if (was && !open) {
      if (focus.within.current) refocusToggle();
      focus.within.current = false;
    }
  }, [open, focusRequest]);

  // The drawer is non-modal: no focus trap. It closes when the user leaves it by
  // pointer, keyboard focus or typing elsewhere, so it never covers the control
  // that receives the input. Modal sheets opened from it are part of it.
  useLayoutEffect(() => {
    if (!drawer || !open) return undefined;
    const node = aside.current;
    const outside = (target) => !node.contains(target) && !inSheet(target);
    // The toggle's own click closes the drawer.
    const elsewhere = (target) => outside(target) && !document.getElementById(TOGGLE_ID)?.contains(target);
    const onPointer = (event) => {
      if (elsewhere(event.target)) close.current();
    };
    // focusin, not focusout: window blur or focus leaving the document keeps it open.
    // Focus already sits where the user chose; the drawer just stops covering it.
    const onFocus = (event) => {
      if (outside(event.target)) close.current();
    };
    // An automatic open (a tab=details entry) can cover a control that kept focus.
    const onKey = (event) => {
      if (!MODIFIER_KEYS.has(event.key) && elsewhere(event.target)) close.current();
    };
    document.addEventListener('pointerdown', onPointer);
    document.addEventListener('focusin', onFocus);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('pointerdown', onPointer);
      document.removeEventListener('focusin', onFocus);
      document.removeEventListener('keydown', onKey);
    };
  }, [drawer, open]);

  // Escape closes the drawer. The non-modal column stays open and Escape only
  // returns focus to the toggle, so keyboard users get back as directly as in.
  function onKeyDown(event) {
    if (event.key !== 'Escape' || event.defaultPrevented) return;
    event.preventDefault();
    if (drawer) setOpen(false);
    else document.getElementById(TOGGLE_ID)?.focus({ preventScroll: true });
  }

  function onTabKey(event) {
    const index = tabs.indexOf(active);
    const next = event.key === 'ArrowRight' ? tabs[(index + 1) % tabs.length]
      : event.key === 'ArrowLeft' ? tabs[(index + tabs.length - 1) % tabs.length]
        : event.key === 'Home' ? tabs[0] : event.key === 'End' ? tabs[tabs.length - 1] : null;
    if (!next) return;
    event.preventDefault();
    onSelect(next.id);
    document.getElementById(`inspector-tab-${next.id}`)?.focus();
  }

  return html`<aside id=${INSPECTOR_ID} class=${cx('detail-inspector', drawer && 'inspector-drawer')}
    aria-label="Inspector" hidden=${!open} ref=${aside} onKeyDown=${onKeyDown} onClick=${onClick}
    onFocusIn=${focus.onFocusIn} onFocusOut=${focus.onFocusOut}>
    ${open ? html`<div class="inspector-bar">
        <div class="segmented inspector-tabs" role="tablist" aria-label="Inspector views" onKeyDown=${onTabKey}>
          ${tabs.map((tab) => html`<button type="button" role="tab" key=${tab.id} id=${`inspector-tab-${tab.id}`}
            aria-controls=${`inspector-panel-${tab.id}`} aria-selected=${tab === active ? 'true' : 'false'}
            tabindex=${tab === active ? '0' : '-1'} class=${cx('segment', tab === active && 'segment-active')}
            onClick=${() => onSelect(tab.id)}>${tab.label}${tab.indicator ? html`<span class="inspector-tab-dot"
              aria-hidden="true"></span><span class="visually-hidden">, has content</span>` : null}</button>`)}
        </div>
        ${drawer ? html`<button type="button" class="icon-button" id="inspector-close" aria-label="Hide inspector"
          title="Hide inspector" onClick=${() => setOpen(false)}>✕</button>` : null}
      </div>
      <div class="inspector-panel" id=${`inspector-panel-${active.id}`} role="tabpanel"
        aria-labelledby=${`inspector-tab-${active.id}`} tabindex="0">${active.render()}</div>` : null}
  </aside>`;
}
