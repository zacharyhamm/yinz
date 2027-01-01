// Modal bottom sheets: role=dialog, aria-modal, labelled; focus trap; Escape and
// backdrop dismiss; focus returns to the opener; background scroll is locked
// with a body class (never inline styles) and released on close.
//
// The open work runs in a layout effect, synchronously in Preact's commit: the
// vendored hooks defer plain effects until after paint, and in that window the
// dialog exists while focus is still outside it and Escape/Tab are unhandled, so a
// key pressed as the sheet appears would be lost.
import { html, useLayoutEffect, useRef, cx } from './ui.js';

const FOCUSABLE = 'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), summary, [tabindex]:not([tabindex="-1"])';
let openCount = 0;
// iOS Safari does not focus buttons on tap, so remember the last activated control
// as the opener to restore focus to.
let lastActivated = null;
if (typeof document !== 'undefined') {
  document.addEventListener('click', (e) => {
    const target = e.target && e.target.closest ? e.target.closest(FOCUSABLE) : null;
    if (target) lastActivated = target;
  }, true);
}

function lockScroll() {
  openCount += 1;
  document.body.classList.add('scroll-locked');
}

function releaseScroll() {
  openCount = Math.max(0, openCount - 1);
  if (openCount === 0) document.body.classList.remove('scroll-locked');
}

// A backdrop press must not focus the page behind it: focus stays in the sheet until
// it closes and then returns to the opener, as with Close and Escape.
function keepFocus(event) {
  event.preventDefault();
}

/**
 * Keep the layer of a `tall` sheet on the part of the page that the on-screen keyboard leaves
 * visible. Browsers lay fixed elements out behind it, where the end of a list cannot be reached.
 * CSP disallows inline styles.
 */
function useVisibleViewport(tall) {
  useLayoutEffect(() => {
    const viewport = window.visualViewport;
    if (!tall || !viewport || !('adoptedStyleSheets' in document)) return undefined;
    const sheet = new CSSStyleSheet();
    document.adoptedStyleSheets.push(sheet);
    // A pinch zoom also shows less of the page, and must not change its layout.
    const measure = () => sheet.replaceSync(viewport.scale > 1.01 ? ''
      : `.sheet-layer-tall { --visible-top: ${viewport.offsetTop}px; --visible-height: ${viewport.height}px; }`);
    viewport.addEventListener('resize', measure);
    viewport.addEventListener('scroll', measure);
    measure();
    return () => {
      viewport.removeEventListener('resize', measure);
      viewport.removeEventListener('scroll', measure);
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter((candidate) => candidate !== sheet);
    };
  }, [tall]);
}

/** `tall` keeps the height whatever the content, and above the on-screen keyboard. */
export function Sheet({ id, title, onClose, children, footer, wide = false, tall = false, inactive = false, opener, fallbackFocusRef }) {
  const panel = useRef(null);
  const titleId = `${id}-title`;
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  useVisibleViewport(tall);
  useLayoutEffect(() => {
    const active = document.activeElement;
    const returnFocus = opener || (active && active !== document.body ? active : lastActivated);
    lockScroll();
    const node = panel.current;
    const first = node && (node.querySelector('[data-autofocus]') || node.querySelector(FOCUSABLE));
    if (first) first.focus();
    else if (node) node.focus();
    const onKey = (e) => {
      if (node?.closest('[inert]')) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeRef.current();
        return;
      }
      if (e.key !== 'Tab' || !node) return;
      const items = [...node.querySelectorAll(FOCUSABLE)].filter((el) => el.offsetParent !== null || el === document.activeElement);
      if (!items.length) {
        e.preventDefault();
        node.focus();
        return;
      }
      const firstItem = items[0];
      const last = items[items.length - 1];
      if (e.shiftKey && (document.activeElement === firstItem || !node.contains(document.activeElement))) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && (document.activeElement === last || !node.contains(document.activeElement))) {
        e.preventDefault();
        firstItem.focus();
      }
    };
    document.addEventListener('keydown', onKey, true);
    return () => {
      document.removeEventListener('keydown', onKey, true);
      releaseScroll();
      const restoreFocus = () => {
        const target = returnFocus?.isConnected && typeof returnFocus.focus === 'function'
          ? returnFocus : fallbackFocusRef?.current;
        if (target?.isConnected) target.focus({ preventScroll: true });
      };
      if (opener) {
        // The reader may still be inert during preview unmount.
        queueMicrotask(() => {
          if (document.activeElement === document.body) restoreFocus();
        });
      } else {
        restoreFocus();
      }
    };
  }, []);
  return html`<div class=${cx('sheet-layer', tall && 'sheet-layer-tall')} inert=${inactive}>
    <div class="sheet-backdrop" data-testid="sheet-backdrop" onMouseDown=${keepFocus} onClick=${() => closeRef.current()}></div>
    <div class=${cx('sheet', wide && 'sheet-wide', tall && 'sheet-tall')} id=${id} role="dialog" aria-modal=${inactive ? null : 'true'} aria-labelledby=${titleId} tabindex="-1" ref=${panel}>
      <div class="sheet-head">
        <h2 class="sheet-title" id=${titleId}>${title}</h2>
        <button type="button" class="sheet-close icon-button" aria-label="Close" onClick=${() => closeRef.current()}>✕</button>
      </div>
      <div class="sheet-body">${children}</div>
      ${footer ? html`<div class="sheet-foot">${footer}</div>` : null}
    </div>
  </div>`;
}

export function ConfirmSheet({ id, title, message, confirmLabel, confirmId, onConfirm, onClose, danger = false, fallbackFocusRef }) {
  return html`<${Sheet} id=${id} title=${title} onClose=${onClose} fallbackFocusRef=${fallbackFocusRef}
    footer=${html`<button type="button" class="button" data-autofocus onClick=${onClose}>Cancel</button>
      <button type="button" id=${confirmId} class=${cx('button', danger ? 'button-danger' : 'button-primary')}
        onClick=${() => { onClose(); onConfirm(); }}>${confirmLabel}</button>`}>
    <p>${message}</p>
  <//>`;
}
