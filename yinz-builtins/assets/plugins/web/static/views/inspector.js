// Right Inspector (720 px and wider): a tabbed panel beside the agent detail.
// At 1100 px and wider it is the workbench's third column; at 720-1099 px it is
// a non-modal drawer over the detail page. The open state belongs to AgentPages
// (app.js) so it survives agent switches; this module owns focus and dismissal.
//
// Tabs are entries of the `tabs` array ({ id, label, render, indicator }):
// Info, Reader, Keys, Prompts and matched plugin sections. DetailView owns the selection, so the
// Timeline, the action toolbar, Term and the Composer can open a tab.
//
// In column mode the inspector can hold one contextual task instead (`task`:
// Start, Move, Close or Check launch). Its header replaces the tablist with
// '← Info' and the task title, and its panel is a labelled region. The task's
// owner keeps its state and submit lock; this module moves focus into the task,
// keeps it there while a request disables the form, returns it to the opener
// when the task ends, and cancels on Escape unless a request is in flight.
import { KEYS } from '../api.js';
import { html, useLayoutEffect, useRef, useState, cx } from './ui.js';

const TOGGLE_ID = 'inspector-toggle';
const INSPECTOR_ID = 'detail-inspector';

export function InspectorToggle({ open, onToggle, disabled = false }) {
  const label = open ? 'Hide inspector' : 'Show inspector';
  return html`<button type="button" class="icon-button inspector-toggle" id=${TOGGLE_ID}
    aria-label=${label} title=${label} aria-expanded=${String(open)} aria-controls=${INSPECTOR_ID}
    aria-disabled=${disabled ? 'true' : null} onClick=${onToggle}>
    <svg aria-hidden="true" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor"
      stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
      <path d="M3 4h18v16H3zM15 4v16M17.5 8h1m-1 3h1" />
    </svg>
  </button>`;
}

// Enabled controls a task can move focus to.
const TASK_CONTROLS = 'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href]';

/** Move focus to the inspector's active tab, or into its task. */
export function focusInspector() {
  const aside = document.getElementById(INSPECTOR_ID);
  const target = aside?.querySelector('[role="tab"][aria-selected="true"]')
    ?? aside?.querySelector(`.inspector-task-head ${TASK_CONTROLS}, .inspector-task ${TASK_CONTROLS}`)
    ?? aside?.querySelector('.inspector-task');
  target?.focus({ preventScroll: true });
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

/** Focus a usable element, or report that it cannot take focus. */
function focusUsable(element) {
  if (!element?.isConnected || element.disabled || element.getAttribute('aria-disabled') === 'true') return false;
  element.focus({ preventScroll: true });
  return document.activeElement === element;
}

// The column's narrowest width, and the least it leaves the center. app.css clamps
// the column with the same two numbers, so a narrower window always wins.
export const INSPECTOR_MIN = 280;
export const CENTER_MIN = 480;
const RESIZE_STEP = 16;
const RESIZE_PAGE = 80;

// The chosen width in px, or null for the default. It outlives the keyed views,
// and storage keeps it across reloads where the browser allows that.
let chosenWidth;
function storedWidth(storage) {
  if (chosenWidth === undefined) {
    const value = Number(storage?.get(KEYS.inspectorWidth).value);
    chosenWidth = Number.isInteger(value) && value >= INSPECTOR_MIN && value <= 10000 ? value : null;
  }
  return chosenWidth;
}

/**
 * The column's left edge, as a focusable separator: drag it, or use the arrow keys
 * (Shift for larger steps), Home for the narrowest and End for the widest width.
 * Double-click or Enter restores the default. The width goes through a constructed
 * stylesheet because the CSP allows no inline styles, so browsers without them (Safari
 * before 16.4) keep the default width and get no separator.
 */
function InspectorResizer({ aside, storage }) {
  const [size, setSize] = useState({ now: INSPECTOR_MIN, max: INSPECTOR_MIN });
  const sheet = useRef(null);
  const drag = useRef(null);
  const bounds = () => {
    const { right } = aside.current.getBoundingClientRect();
    const list = document.querySelector('.desktop-workbench > .list-page').getBoundingClientRect();
    return { right, max: Math.max(INSPECTOR_MIN, Math.floor(right - list.right - CENTER_MIN)) };
  };
  const paint = (width) => sheet.current.replaceSync(width === null ? '' : `.desktop-workbench { --inspector-width: ${width}px; }`);
  const clamp = (width) => Math.round(Math.max(INSPECTOR_MIN, Math.min(bounds().max, width)));
  const commit = (width) => {
    chosenWidth = width;
    paint(width);
    if (width === null) storage?.remove(KEYS.inspectorWidth);
    else storage?.set(KEYS.inspectorWidth, String(width));
  };
  useLayoutEffect(() => {
    sheet.current = new CSSStyleSheet();
    document.adoptedStyleSheets.push(sheet.current);
    paint(storedWidth(storage));
    const measure = () => setSize((value) => {
      const now = Math.round(aside.current.getBoundingClientRect().width);
      const { max } = bounds();
      return value.now === now && value.max === max ? value : { now, max };
    });
    const observer = new ResizeObserver(measure);
    observer.observe(aside.current);
    observer.observe(aside.current.parentElement);
    measure();
    return () => {
      observer.disconnect();
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter((candidate) => candidate !== sheet.current);
    };
  }, []);
  function onPointerDown(event) {
    if (event.button !== 0) return;
    endDrag(null, true);
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    event.currentTarget.focus({ preventScroll: true, focusVisible: false });
    const left = aside.current.getBoundingClientRect().left;
    drag.current = { id: event.pointerId, offset: event.clientX - left, start: chosenWidth, width: null };
  }
  function onPointerMove(event) {
    const current = drag.current;
    if (current?.id !== event.pointerId) return;
    if (!event.buttons) {
      endDrag(event, true); // The release happened where this page could not see it.
      return;
    }
    current.width = clamp(bounds().right - event.clientX + current.offset);
    paint(current.width);
  }
  function endDrag(event, keep) {
    const current = drag.current;
    if (!current || (event && current.id !== event.pointerId)) return;
    drag.current = null;
    if (current.width === null) return;
    if (keep) commit(current.width);
    else paint(current.start);
  }
  function onKeyDown(event) {
    if (event.key === 'Escape' && drag.current) {
      event.preventDefault();
      endDrag(null, false);
      return;
    }
    const step = event.shiftKey ? RESIZE_PAGE : RESIZE_STEP;
    const width = { ArrowLeft: size.now + step, ArrowRight: size.now - step, Home: INSPECTOR_MIN, End: size.max }[event.key];
    if (event.ctrlKey || event.altKey || event.metaKey || (width === undefined && event.key !== 'Enter')) return;
    event.preventDefault();
    commit(width === undefined ? null : clamp(width));
  }
  return html`<div class="inspector-resizer" id="inspector-resizer" role="separator" tabindex="0" aria-orientation="vertical"
    aria-label="Inspector width" aria-controls=${INSPECTOR_ID} aria-valuemin=${INSPECTOR_MIN} aria-valuemax=${size.max} aria-valuenow=${size.now}
    aria-valuetext=${`${size.now} pixels`} title="Drag to resize. Double-click to reset."
    onPointerDown=${onPointerDown} onPointerMove=${onPointerMove} onPointerUp=${(event) => endDrag(event, true)}
    onPointerCancel=${(event) => endDrag(event, false)} onLostPointerCapture=${(event) => endDrag(event, true)} onDblClick=${() => commit(null)} onKeyDown=${onKeyDown}></div>`;
}

/**
 * `mode` is 'column' or 'drawer'. `focusRequest` is set by user-initiated
 * opens (the toggle and the tab openers): `true` moves focus to the active
 * tab, an element id moves it to that element inside the panel. It is honored
 * whether or not the inspector was already open, and `consumeFocus` clears it
 * so a later render or remount never replays it. Automatic opens (a
 * tab=details entry, the roomy default) never move focus.
 *
 * `task` ({ id, key, title, back, busy, onExit, render, fallbackFocus }) shows a
 * task instead of the tabs, in column mode only. Focus enters it on mount and
 * whenever its key changes. While `busy`, the disabled form drops focus to
 * <body>, so the task's region holds it: Escape and Tab stay in the panel. When
 * the request settles with the task still open (a failed reply), focus returns
 * to the control last focused in it. When it ends, focus returns to the control
 * that opened it, or to `fallbackFocus()`, but only if focus fell to <body> or
 * was still inside the task.
 */
export function Inspector({ mode, open, focusRequest, consumeFocus, setOpen, tabs, selected, onSelect, onClick, task = null, storage = null }) {
  const aside = useRef(null);
  const region = useRef(null);
  const active = tabs.find((tab) => tab.id === selected) ?? tabs[0];
  const drawer = mode === 'drawer';
  const shown = open || !!task;
  const wasOpen = useRef(shown);
  const focus = useFocusWithin(aside);
  const close = useRef(null);
  close.current = () => setOpen(false);
  const taskKey = task ? (task.key ?? task.id) : null;
  // The last task shown: its fallback still applies after it ends.
  const taskRef = useRef(task);
  if (task) taskRef.current = task;
  const opener = useRef(null);
  // The control last focused inside the task, restored after a request settles.
  const lastTaskFocus = useRef(null);
  const taskBusy = !!task?.busy;

  useLayoutEffect(() => {
    if (!taskKey) return undefined;
    const { id } = task;
    const node = region.current;
    const before = document.activeElement;
    if (opener.current?.id !== id) {
      const usable = before && before !== document.body && !node.contains(before);
      opener.current = { id, element: usable ? before : opener.current?.element ?? null };
    }
    (node.querySelector('[data-autofocus]') ?? node.querySelector(TASK_CONTROLS) ?? node).focus({ preventScroll: true });
    // An unmounting inspector still holds its DOM here; a replaced task does not.
    const box = aside.current;
    return () => {
      const now = document.activeElement;
      if (now && now !== document.body && !node.contains(now) && !box.contains(now)) return;
      if (!focusUsable(opener.current?.element)) taskRef.current?.fallbackFocus?.()?.focus({ preventScroll: true });
    };
  }, [taskKey]);

  // Disabling the focused submit button or field drops focus to <body>, where
  // the aside's Escape handler never sees a key. Keep it on the region while the
  // request is in flight, and back on the last control once it settles.
  useLayoutEffect(() => {
    const node = region.current;
    if (!taskKey || !node) return;
    const now = document.activeElement;
    const lost = !now || now === document.body || (node.contains(now) && now.matches(':disabled'));
    if (taskBusy) {
      if (lost) node.focus({ preventScroll: true });
      return;
    }
    if (!lost && now !== node) return;
    const last = lastTaskFocus.current;
    if (last && node.contains(last) && focusUsable(last)) return;
    (node.querySelector('[data-autofocus]') ?? node.querySelector(TASK_CONTROLS) ?? node).focus({ preventScroll: true });
  }, [taskBusy]);
  function onFocusIn(event) {
    focus.onFocusIn();
    const node = region.current;
    if (node && event.target !== node && node.contains(event.target)) lastTaskFocus.current = event.target;
  }

  useLayoutEffect(() => {
    const was = wasOpen.current;
    wasOpen.current = shown;
    if (open && focusRequest && !task) {
      consumeFocus();
      const wanted = typeof focusRequest === 'string' ? document.getElementById(focusRequest) : null;
      const target = wanted && aside.current.contains(wanted) ? wanted : document.getElementById(`inspector-tab-${active.id}`);
      target?.focus({ preventScroll: true });
    }
    // The closed inspector renders no content, so focus inside it falls to body.
    // Focus lost elsewhere (a tier change) belongs to app.js.
    if (was && !shown) {
      if (focus.within.current) refocusToggle();
      focus.within.current = false;
    }
  }, [shown, focusRequest, !!task]);

  // If a publisher disappears or replaces the focused view, restore the
  // tab stop without disturbing focus in the center or agent list.
  useLayoutEffect(() => {
    if (!open || task || !active) return;
    const button = document.getElementById(`inspector-tab-${active.id}`);
    // Info can temporarily hold focus while the selected plugin is being verified.
    const focused = document.activeElement;
    if ((focus.within.current && focused === document.body) ||
        (active.key && focused === document.getElementById('inspector-tab-info'))) {
      button?.focus({ preventScroll: true });
    }
    button?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }, [open, !!task, active?.id, active?.key]);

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
  // In a task, Escape cancels it, and does nothing while a request is in flight.
  function onKeyDown(event) {
    if (event.key !== 'Escape' || event.defaultPrevented) return;
    event.preventDefault();
    if (task) {
      if (!task.busy) task.onExit();
    } else if (drawer) setOpen(false);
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

  const titleId = task && `${task.id}-title`;
  return html`<aside id=${INSPECTOR_ID} class=${cx('detail-inspector', drawer && 'inspector-drawer')}
    aria-label="Inspector" hidden=${!shown} ref=${aside} onKeyDown=${onKeyDown} onClick=${onClick}
    onFocusIn=${onFocusIn} onFocusOut=${focus.onFocusOut}>
    ${task ? html`<div class="inspector-bar inspector-task-head">
        ${task.back ? html`<button type="button" class="button inspector-task-back" id="inspector-task-back"
          disabled=${task.busy} onClick=${() => { if (!task.busy) task.onExit(); }}>← Info</button>` : null}
        <h2 class="inspector-task-title" id=${titleId}>${task.title}</h2>
      </div>
      <section class="inspector-panel inspector-task" id=${task.id} role="region" aria-labelledby=${titleId}
        tabindex="-1" ref=${region}>${task.render()}</section>`
    : open ? html`<div class="inspector-bar">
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
    ${shown && !drawer && 'adoptedStyleSheets' in document ? html`<${InspectorResizer} aside=${aside} storage=${storage} />` : null}
  </aside>`;
}
