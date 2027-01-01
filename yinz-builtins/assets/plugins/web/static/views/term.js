import { useNativeCharacterWidths } from './character-width.mjs';
import { reportMouseInCells } from './mouse-cells.mjs';
import { Terminal } from '../vendor/xterm.mjs';
import { QUICK_KEYS, describeError } from '../api.js';
import { APPLE, html, useLayoutEffect, useRef, useState, usePoller, Banner, QuickKeys, cx, responseText } from './ui.js';

// xterm updates these sheets when its font metrics or palette change. Constructed
// stylesheets let the document retain its external-only content security policy.
function registerTerminalStyles() {
  if (customElements.get('yinz-xterm-style')) return;
  class TerminalStyles extends HTMLElement {
    sheet = new CSSStyleSheet();
    connectedCallback() {
      document.adoptedStyleSheets.push(this.sheet);
    }
    disconnectedCallback() {
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter((sheet) => sheet !== this.sheet);
    }
    set textContent(css) {
      this.sheet.replaceSync(css);
    }
  }
  customElements.define('yinz-xterm-style', TerminalStyles);
}

const maxInputBytes = 16 * 1024;
// Without the stream, input is written at once but at most this often, so writes
// and the reads that follow them stay within the session's request budget.
const minWriteGapMs = 40;

// The native terminal stream and its close codes (docs/WEB.md#terminal-socket).
const streamPath = '/api/agent/term/socket?output=binary-v1';
const maxMessageBytes = 4 * 1024 * 1024;
const maxHeaderBytes = 1024;
const headerDecoder = new TextDecoder('utf-8', { fatal: true });
const cursorEncoder = new TextEncoder();
// Match the native terminal's maximum size on each axis.
const validDimension = (n) => Number.isInteger(n) && n > 0 && n <= 4096;

/** Decode only the header. xterm handles output split across messages, including inside UTF-8. */
export function decodeBinaryFrame(buffer, admission) {
  if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < 4 || buffer.byteLength > maxMessageBytes) {
    throw new Error('Invalid terminal message length');
  }
  const length = new DataView(buffer).getUint32(0, false);
  if (!length || length > maxHeaderBytes || 4 + length > buffer.byteLength) {
    throw new Error('Invalid terminal header length');
  }
  const message = JSON.parse(headerDecoder.decode(new Uint8Array(buffer, 4, length)));
  const frame = message?.terminal;
  if (message?.type !== 'frame' || !frame || typeof frame !== 'object' || Array.isArray(frame)
      || 'data' in frame || 'input' in frame
      || !validDimension(frame.cols) || !validDimension(frame.rows)
      || typeof frame.cursor !== 'string' || !frame.cursor || /[\uD800-\uDFFF]/u.test(frame.cursor)
      || cursorEncoder.encode(frame.cursor).length > 64
      || typeof frame.snapshot !== 'boolean' || typeof frame.snapshot_continues !== 'boolean'
      || typeof frame.supports_kitty_keyboard_protocol !== 'boolean'
      || ('input' in message && (!admission || typeof message.input !== 'boolean'))) {
    throw new Error('Invalid terminal frame');
  }
  frame.data = new Uint8Array(buffer, 4 + length);
  return message;
}

/**
 * Reads until `apply` wants no more. A page that was hidden meanwhile stops at the frame it has:
 * every read tells the pane's program that somebody watches it. The next read resumes there.
 */
export async function readFrames({ read, apply, isHidden }) {
  for (;;) {
    const result = await read();
    if (!await apply(result) || isHidden()) return result;
  }
}

const pollCodes = new Set([4400, 4403, 4429]);
const retryCodes = new Set([1001, 1013]);
const maxRetryMs = 30000;
// Consecutive failed resumes, about thirty seconds of backoff, before polling instead.
const maxResumeAttempts = 6;
// A stream that stayed up this long after its first frame resumes without backoff. One
// that fails sooner, such as a peer that cannot hold reads, backs off as it repeats.
const stableStreamMs = 10000;
// A read the owning screen rejected, such as a pane paused in desktop scrollback,
// retries at this steady pace: it clears when the desktop returns, not with time.
const rejectedRetryMs = 1000;
// Each socket message spends one of the listener's input tokens (100 per second,
// burst 200). Wheel and motion reports can come faster, so the stream sends at most
// this often and input that waits coalesces into the queued batch.
const minStreamGapMs = 12;
// A key sent this shortly before a stream ends may not have reached the pane, even if
// output arrived after it: that can have been on its way already.
const maxFlightMs = 500;
// The close code of a connection that broke without a close from the server.
const brokenCode = 1006;
// How long a planned rollover keeps what the user types. After that the screen may have
// moved on, so it is dropped instead.
const maxHoldMs = 5000;
// Keys lost while the terminal took no input take the rest of their burst with them,
// until the user pauses this long.
const burstGapMs = 1000;
// A reconnect shorter than this does not dim the screen.
const dimDelayMs = 300;
const copiedMs = 2000;
// WebSocket.OPEN, without the global: browsers without WebSocket poll instead.
const socketOpen = 1;
// Gaps and stream ages are measured on the monotonic clock. A wall clock that steps
// back would hold input for the size of the step.
const elapsedMs = () => performance.now();

// The terminal palette in yinz-config/assets/themes/swamp.kdl.
const swampTheme = {
  foreground: '#d1d5db', background: '#0a0a0a',
  black: '#0a0a0a', red: '#f87171', green: '#39dd14', yellow: '#fb923c',
  blue: '#60a5fa', magenta: '#d946ef', cyan: '#00cccc', white: '#d1d5db',
  brightBlack: '#6b7280', brightRed: '#fca5a5', brightGreen: '#39ff14', brightYellow: '#fbbf24',
  brightBlue: '#93c5fd', brightMagenta: '#ff00ff', brightCyan: '#00ffff', brightWhite: '#ffffff',
  cursor: '#39ff14', cursorAccent: '#0a0a0a',
  selectionBackground: '#39ff14', selectionForeground: '#0a0a0a',
};

const terminalKeys = new Map([
  ['Enter', 'Enter'], ['Escape', 'Esc'], ['Tab', 'Tab'], ['Backspace', 'Backspace'],
  ['ArrowLeft', 'Left'], ['ArrowRight', 'Right'], ['ArrowUp', 'Up'], ['ArrowDown', 'Down'],
  ...['Home', 'End', 'PageUp', 'PageDown', 'Delete', 'Insert'].map((name) => [name, name]),
]);

function negotiatedKey(event) {
  if (event.type !== 'keydown' || event.isComposing || event.keyCode === 229 || event.getModifierState('AltGraph')) return;
  const { key, ctrlKey, altKey, shiftKey, metaKey } = event;
  // Let the browser dispatch clipboard events and xterm handle composed text.
  if (((metaKey || (ctrlKey && shiftKey)) && ['c', 'v', 'x'].includes(key.toLowerCase()))
      || (shiftKey && key === 'Insert')) return;
  const modifiers = [];
  if (ctrlKey) modifiers.push('Ctrl');
  if (altKey) modifiers.push('Alt');
  if (shiftKey) modifiers.push('Shift');
  if (metaKey) modifiers.push('Super');
  if (!modifiers.length && key !== 'Escape') return;
  let bare = terminalKeys.get(key);
  if (!bare && /^F(?:[1-9]|1[0-9]|2[0-4])$/.test(key)) bare = { F: Number(key.slice(1)) };
  if (!bare && (ctrlKey || altKey || metaKey) && [...key].length === 1) bare = { Char: key };
  if (bare) return { bare_key: bare, key_modifiers: modifiers };
}

const plainChord = (event, key) => event.type === 'keydown' && event.key.toLowerCase() === key && !event.altKey && !event.shiftKey;
/** Ctrl+C, which interrupts unless it copies a selection. On Apple devices Cmd+C copies, so it always interrupts. */
const isInterrupt = (event) => plainChord(event, 'c') && event.ctrlKey && !event.metaKey;
/** F6 alone leaves the terminal. With a modifier it goes to the pane. */
const isLeave = (event) => plainChord(event, 'f6') && !event.ctrlKey && !event.metaKey;

/** Moves focus out of the terminal: to the prompt box, or else to the selected view's tab. */
function leaveTerminal() {
  (document.querySelector('#composer-input:not([disabled])')
    ?? document.querySelector('.detail-header [role="tab"][aria-selected="true"]'))?.focus({ preventScroll: true });
}

/**
 * Decides whether typed keys are sent. Keys that arrive while the terminal takes no
 * input are dropped, and so is the rest of that burst, until no key arrives for
 * `gapMs`: the tail of a sentence can say something else. Nothing is kept or replayed.
 * `onChange` gets 'burst' while keys are dropped, 'told' after the burst, and null once
 * a key is sent again.
 */
export function createTypingGate({ gapMs = burstGapMs, onChange, setTimeout: setTimer = globalThis.setTimeout, clearTimeout: clearTimer = globalThis.clearTimeout }) {
  let burst = null;
  function clear() {
    if (burst !== null) clearTimer(burst);
    burst = null;
  }
  function lose() {
    clear();
    burst = setTimer(() => {
      burst = null;
      onChange('told');
    }, gapMs);
    onChange('burst');
  }
  function reset() {
    clear();
    onChange(null);
  }
  return {
    lose,
    /** Keys were lost before the ones typed now, which are not their tail. */
    tell() {
      if (burst === null) onChange('told');
    },
    reset,
    stop: clear,
    /** The user is still typing in an input method, whose keys do not arrive one by one. */
    extend() {
      if (burst !== null) lose();
    },
    /**
     * Whether a key may be sent now. `urgent` keys (Esc, Ctrl+C) do not wait for the burst
     * to end, but they do not end it: the ordinary keys after them are still its tail.
     */
    admits(accepting, urgent = false) {
      if (!accepting || burst !== null) {
        lose();
        return accepting && urgent;
      }
      reset();
      return true;
    },
  };
}

/**
 * The one status line of the terminal: `{ text, hint, busy, wayIn }`. `trouble` means
 * that a banner says why the terminal takes no input. `wayIn` labels the control that
 * moves the focus into the terminal, which only the desktop needs. `wide` (720 px and
 * wider) has room to name the way out.
 */
export function terminalStatus({ phase, trouble = false, lost = null, copied = false, typing = false, desktop = false, wide = desktop }) {
  const line = (text, more) => ({ text, hint: null, busy: false, wayIn: null, ...more });
  if (copied) return line('Copied.');
  const live = phase === 'live';
  const outside = desktop && !typing;
  if (lost && live) {
    // Short enough to leave room for the control in a narrow Split.
    if (outside) return line('Some keys were not sent.', { wayIn: 'Type again' });
    return line(lost === 'burst' ? 'Some keys were not sent. Pause, then type again.' : 'Some keys were not sent. Check the line.');
  }
  const busy = !live && phase !== 'stopped' && !trouble;
  const doing = phase === 'connecting' ? 'Connecting…' : 'Reconnecting…';
  if (lost) return line(busy ? `${doing} some keys were not sent.` : 'Typing is paused. Some keys were not sent.', { busy });
  if (busy) {
    if (!desktop || phase === 'holding') return line(doing, { busy });
    return line(phase === 'connecting' ? 'Connecting to the terminal…' : 'Reconnecting… typing is paused.', { busy });
  }
  // Short enough to stay beside the controls at 720 px, so it moves nothing.
  if (!desktop) return line(null, wide && live && typing ? { hint: 'F6 leaves Term.' } : null);
  if (!live) return line('Typing is paused.');
  return outside ? line(null, { wayIn: 'Type in terminal' }) : line('Typing goes to this agent.', { hint: 'F6 leaves the terminal.' });
}

const fontSize = 14;
// Text sizes in px: the readable minimum, the largest that fitting may reach, and the
// fitted size below which the readable minimum is offered.
const READABLE_TEXT = 11;
const MAX_TEXT = 18;
const TIGHT_TEXT = 10;
// The last choice between readable and fitted text, for the terminals opened after it.
// Until there is one, phones start readable.
let readableChoice = null;
// The agent of the last terminal and what it said about lost keys, for one that replaces
// it under the same hands.
let before = null;

/**
 * `onAllKeys` (720 px and wider, with actions) adds an 'All 19 keys →' control
 * to the status row that opens the inspector's Keys tab; `allKeysBlocked` marks
 * it unavailable while a busy inspector task holds the column; `allKeysShown` is its
 * aria-expanded state. Keys go through /api/agent/keys, not this socket.
 * `desktop` takes the terminal out of the tab order: Tab belongs to the pane once it is
 * inside, so a control in the status row is the way in. F6 is the way out at every width,
 * and `wide` names it.
 * `resumed`: it replaces a terminal that had the focus. It takes the focus over if both
 * are the same agent's, as after /clear.
 */
export function TermPanel({ env, target, onTargetGone, desktop = false, wide = desktop, onAllKeys = null, allKeysShown = false, allKeysBlocked = false, resumed = false }) {
  const host = useRef(null);
  const stage = useRef(null);
  const session = useRef(null);
  // 'connecting' until the first live frame, then 'live', 'holding' across a planned
  // rollover, 'paused' until the next live frame, or 'stopped' until Reconnect.
  const [phase, setPhase] = useState('connecting');
  const ready = phase === 'live';
  // Typed keys that were not sent (createTypingGate).
  const [lost, setLost] = useState(null);
  const [typing, setTyping] = useState(false);
  const [copied, setCopied] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [dim, setDim] = useState(false);
  const [warning, setWarning] = useState('');
  const [streamError, setStreamError] = useState('');
  const [sizeWarning, setSizeWarning] = useState('');
  // Whether fitting the width would make the text too small to read, and what to do then.
  const [tight, setTight] = useState(false);
  const [readable, setReadable] = useState(() => readableChoice ?? !window.matchMedia('(min-width: 720px)').matches);
  const readableRef = useRef(readable);
  readableRef.current = readable;
  const feedback = useRef(null);
  const keyArea = useRef(null);
  // The stream carries frames and input outside component state. Polling takes over
  // when the server or the plugin refuses it.
  const [polling, setPolling] = useState(false);
  const [state, refresh] = usePoller({
    key: 'term', intervalMs: env.config.poll.screen_ms, env, enabled: polling,
    run: async ({ signal }) => {
      const active = session.current;
      return readFrames({
        isHidden: env.visibility.isHidden,
        read: () => {
          const after = active.cursor;
          return env.api.post('/api/agent/term', { agent: target, ...(after && { after }) }, { signal });
        },
        apply: async (r) => {
          if (signal.aborted || session.current !== active) return false;
          const response = r.data?.response;
          const frame = response?.terminal;
          if (!r.ok || response?.outcome !== 'ok' || !frame) {
            active.pause();
            if (r.status === 409 || response?.outcome === 'target_changed') active.targetGone();
            return false;
          }
          return await active.apply(frame, () => !signal.aborted && session.current === active) === 'more';
        },
      });
    },
  });
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;
  // The effect below outlives renders; call the parent's current handler.
  const onTargetGoneRef = useRef(onTargetGone);
  onTargetGoneRef.current = onTargetGone;

  useLayoutEffect(() => {
    registerTerminalStyles();
    const term = new Terminal({ scrollback: 2000, fontSize, theme: swampTheme, allowProposedApi: true, screenReaderMode: true });
    useNativeCharacterWidths(term);
    reportMouseInCells(term);
    const controller = new AbortController();
    // `holding` queues input across a planned stream rollover without sending it.
    // `streamInput` is the open stream's grant to carry input. Without it, input takes
    // the plugin's input route, which decides each write.
    // `writing` is the frame being written to the terminal, until its cursor is recorded.
    const active = { term, cursor: null, replay: null, accepting: false, holding: false, uncertain: false, queue: [], sending: false, polling: false, streamInput: false, writing: null };
    session.current = active;
    term.open(host.current);
    const fontFamily = getComputedStyle(host.current).fontFamily;
    // Changing fontFamily remeasures xterm's cells. Fit observes the resulting grid size.
    document.fonts.load(`${term.options.fontSize}px ${fontFamily}`).then(() => {
      if (!controller.signal.aborted) term.options.fontFamily = fontFamily;
    }, () => { /* Keep xterm's monospace fallback if the font is unavailable. */ });

    const layout = new CSSStyleSheet();
    document.adoptedStyleSheets.push(layout);
    const grid = host.current.querySelector('.xterm-screen');
    const scroll = stage.current.parentElement;
    let pinned = true;
    let readingOffset = 0;
    let scale = 1;
    let shownRows = 0;
    let settled = null; // where fit() left the panel, until the reader scrolls
    let viewportHeight, viewportWidth, contentHeight, paddingTop;
    const rememberScroll = () => {
      // Reflow can clamp scrollTop and fire scroll before the resize observer.
      // A clamp leaves scrollTop at the new maximum, so ignore that position. A
      // scroll made just before a resize can arrive in the resize's frame, ahead
      // of fit(). It sits below the new maximum (scroll anchoring is off) and was
      // made in the geometry fit() last saw, so measure it there.
      if (viewportHeight === undefined) return;
      // Output that shrinks and grows again clamps the position. That is not the reader.
      if (scroll.scrollTop === settled) return;
      settled = null;
      if ((scroll.clientHeight !== viewportHeight || scroll.clientWidth !== viewportWidth
          || scroll.scrollHeight !== contentHeight)
          && scroll.scrollTop >= scroll.scrollHeight - scroll.clientHeight - 1) return;
      pinned = contentHeight - viewportHeight - scroll.scrollTop <= 2;
      // Keep the top of the reading area in the grid's unscaled coordinates.
      readingOffset = (scroll.scrollTop - paddingTop) / scale;
    };
    scroll.addEventListener('scroll', rememberScroll, { signal: controller.signal });
    // The last row with text or the cursor. A pane can be much taller than its output.
    const lastRow = () => {
      const { active: buffer } = term.buffer;
      let row = term.rows - 1;
      while (row > buffer.cursorY && !buffer.getLine(buffer.baseY + row)?.translateToString(true).trim()) row -= 1;
      return row;
    };
    const fit = () => {
      const width = grid.offsetWidth;
      if (!width || !stage.current) return;
      const padding = getComputedStyle(scroll);
      const room = scroll.clientWidth - parseFloat(padding.paddingLeft) - parseFloat(padding.paddingRight);
      if (room <= 0) return;
      // Fit the width, but never enlarge past MAX_TEXT. Readable text can be wider than
      // the panel, which then scrolls sideways.
      const fitted = Math.min(room / width, MAX_TEXT / fontSize);
      const small = fitted * fontSize < TIGHT_TEXT;
      setTight(small);
      scale = small && readableRef.current ? READABLE_TEXT / fontSize : fitted;
      // Leave out the blank rows below the output that do not fit, so the end shows text.
      const inner = scroll.clientHeight - parseFloat(padding.paddingTop) - parseFloat(padding.paddingBottom);
      shownRows = lastRow() + 1;
      const height = Math.min(Math.ceil(grid.offsetHeight * scale),
        Math.max(Math.ceil(grid.offsetHeight / term.rows * shownRows * scale), Math.floor(inner)));
      layout.replaceSync(`.term-stage { width: ${width * scale}px; height: ${height}px }
        .term-host { width: ${width}px; transform: scale(${scale}) }`);
      viewportHeight = scroll.clientHeight;
      viewportWidth = scroll.clientWidth;
      contentHeight = scroll.scrollHeight;
      paddingTop = parseFloat(padding.paddingTop);
      const top = pinned ? contentHeight - viewportHeight : readingOffset * scale + paddingTop;
      if (Math.abs(scroll.scrollTop - top) > 1) scroll.scrollTop = top;
      settled = scroll.scrollTop;
    };
    // A reader whom a shorter output left at the end cannot scroll further down to say
    // that they want to stay there. The attempt says so.
    const stay = () => {
      if (scroll.scrollHeight - scroll.clientHeight - scroll.scrollTop > 2) return;
      pinned = true;
      settled = null;
    };
    let touchedAt = null;
    const gestures = { signal: controller.signal, passive: true };
    scroll.addEventListener('wheel', (event) => { if (event.deltaY > 0) stay(); }, gestures);
    scroll.addEventListener('touchstart', (event) => { touchedAt = event.touches[0].clientY; }, gestures);
    scroll.addEventListener('touchmove', (event) => { if (touchedAt - event.touches[0].clientY > 10) stay(); }, gestures);
    // Typing returns to the end, unless that would hide the cursor, as in an editor. A
    // full-screen program without mouse support gets the wheel as arrow keys.
    let wheeling = false;
    term.attachCustomWheelEventHandler(() => {
      wheeling = true;
      queueMicrotask(() => { wheeling = false; });
      return true;
    });
    const follow = () => {
      if (pinned || wheeling || viewportHeight === undefined) return;
      const cursorTop = paddingTop + grid.offsetHeight / term.rows * term.buffer.active.cursorY * scale;
      if (cursorTop < contentHeight - viewportHeight) return;
      pinned = true;
      fit();
    };
    const observer = new ResizeObserver(fit);
    observer.observe(grid);
    observer.observe(scroll);
    fit();
    active.fit = fit;

    let lostNow = null;
    const gate = createTypingGate({ onChange: (now) => {
      lostNow = now;
      if (now === 'burst') setCopied(false); // Else it would seem that the key was sent.
      setLost(now);
    } });
    active.gate = gate;
    function pause() {
      active.accepting = false;
      setPhase((now) => (now === 'connecting' ? now : 'paused'));
    }
    active.pause = pause;
    let holdTimer = null;
    function hold() {
      active.holding = true;
      setPhase('holding');
      // The server still writes input that crosses a planned close.
      streamedAt = -Infinity;
      holdTimer = setTimeout(dropUnsent, maxHoldMs);
    }
    // The stream did not carry on. What it had not sent may no longer fit the screen.
    // `cut`: it ended without a plan, so keys it took just before may not have arrived.
    // `deadLink`: nor may older ones, because nothing came back after them.
    function dropUnsent({ cut = false, deadLink = false } = {}) {
      clearTimeout(holdTimer);
      active.holding = false;
      pause();
      if (unsent() || deadLink || (cut && elapsedMs() - streamedAt < maxFlightMs)) gate.lose();
      active.queue.length = 0;
    }
    const unsent = () => active.queue.some((item) => !item.mouse);
    // When the stream last took typed keys.
    let streamedAt = -Infinity;
    // When typed keys last left by either route, and whether an input request still has some.
    let typedAt = -Infinity;
    let posting = false;
    // Whether typed keys have not reached this conversation, or may have crossed its end.
    // Keys up to an Enter are not in doubt: that Enter is what ends one, as in /clear.
    const keysInDoubt = () => unsent() || posting || elapsedMs() - typedAt < maxFlightMs;
    const endsLine = (item) => item.key === 'enter' || !!item.bytes?.endsWith('\r');
    active.targetGone = () => {
      if (keysInDoubt()) gate.lose();
      active.uncertain = true;
      active.queue.length = 0;
      setPhase('stopped');
      onTargetGoneRef.current();
    };
    function stopInput(reason) {
      gate.lose();
      active.uncertain = true;
      active.queue.length = 0;
      active.accepting = false;
      setPhase('stopped');
      setWarning('Input stopped. The terminal may have received partial input. ' + reason);
    }
    // Writes one frame. 'more' means another read must follow before input resumes:
    // the next snapshot part, or the live catch-up after the last one. 'stale' means
    // the view moved on while writing: to another read, or away from this terminal.
    active.apply = async (frame, current) => {
      if (frame.snapshot) {
        pause();
        term.reset();
        term.resize(frame.cols, frame.rows);
      }
      if (frame.data?.length) {
        const bytes = typeof frame.data === 'string'
          ? Uint8Array.from(atob(frame.data), (c) => c.charCodeAt(0)) : frame.data;
        const written = new Promise((done) => term.write(bytes, done));
        active.writing = written;
        await written;
        if (active.writing === written) active.writing = null;
        // New output changes where the text ends, but not the size of the grid.
        if (session.current === active && lastRow() + 1 !== shownRows) fit();
      }
      if (session.current !== active) return 'stale';
      // The frame is in the terminal even when its read was dropped while it was
      // written, as a hidden page drops its stream. Record it, or the next read would
      // resume from the cursor before it and write it twice.
      const live = current();
      active.cursor = frame.cursor;
      if (frame.snapshot_continues) {
        active.replay = 'parts';
        return live ? 'more' : 'stale';
      }
      // The last part ends at capture time. Follow its live cursor even
      // when a retry or replacement snapshot intervenes.
      if (active.replay === 'parts' || (active.replay === 'live' && frame.snapshot)) {
        active.replay = 'live';
        return live ? 'more' : 'stale';
      }
      // Only the read that is still current releases input.
      if (!live) return 'stale';
      active.replay = null;
      clearTimeout(holdTimer);
      active.holding = false;
      active.accepting = !active.uncertain;
      setPhase(active.accepting ? 'live' : 'stopped');
      setRefreshing(false);
      scheduleWrite();
      return 'live';
    };

    // The stream sends frames as the pane produces output and takes input in order.
    // A close for the connection's lifetime, an update or a dropped network resumes
    // from the cursor; a valid cursor continues as a delta without a reset.
    let stream = null;
    let retries = 0;
    let retryTimer = null;
    // Whether any stream in this view has answered. After one has, an unanswered close
    // is a transient failure (a dropped network, a restarting listener), not a server
    // that cannot stream.
    let streamed = false;
    // A stream released, or a reconnect deferred, while the page was hidden.
    let resumeOnShow = false;
    function poll() {
      active.polling = true;
      setRefreshing(false);
      setStreamError('');
      setPolling(true);
    }
    function connect() {
      clearTimeout(retryTimer);
      retryTimer = null;
      if (controller.signal.aborted || stream || active.polling) return;
      // A frame a dropped stream was still writing records its cursor when it lands.
      // A stream opened before then would resume from the cursor before that frame and
      // write it twice, so open once it has landed.
      if (active.writing) {
        active.writing.then(connect);
        return;
      }
      // Like the pollers, a hidden page holds no stream. Each reconnect authenticates,
      // so a stream left open in a background tab would keep its session from idling out.
      if (env.visibility.isHidden()) {
        resumeOnShow = true;
        return;
      }
      const opened = env.api.socket?.(streamPath, { agent: target, ...(active.cursor && { after: active.cursor }) });
      if (!opened) {
        poll();
        return;
      }
      const { ws } = opened;
      ws.binaryType = 'arraybuffer';
      stream = opened;
      // Whether nothing has arrived since this stream last took typed keys. A dead
      // connection takes them as a live one does, and can stay open for minutes.
      opened.unanswered = false;
      active.streamInput = false;
      // Set when a step throws: later frames must not advance the cursor past it.
      let broken = false;
      const current = () => !broken && stream === opened && session.current === active;
      // A stream the server answered resumes after a failure. One it closed
      // unanswered, or whose upgrade failed, falls back to polling unless an earlier
      // stream in this view has answered.
      let answered = false;
      let rejected = false;
      let firstFrameAt = null;
      // Frames are written one at a time, in arrival order. A step that throws must
      // not skip the close: resume from the cursor before it instead.
      let chain = Promise.resolve();
      const enqueue = (step) => {
        chain = chain.then(step).catch(() => {
          broken = true;
          if (stream === opened) {
            // Stop input immediately, even if the close handshake takes time.
            dropUnsent({ cut: true });
            ws.close();
          }
        });
      };
      ws.addEventListener('message', ({ data }) => {
        opened.unanswered = false;
        enqueue(async () => {
          if (!current()) return;
          let message;
          if (typeof data === 'string') {
            try {
              message = JSON.parse(data);
            } catch { return; } // Legacy peers close a stream they cannot continue.
          } else {
            message = decodeBinaryFrame(data, firstFrameAt === null);
          }
          if (message?.type === 'frame' && message.terminal) {
            answered = true;
            streamed = true;
            if (firstFrameAt === null) {
              firstFrameAt = elapsedMs();
              // Only the plugin's answer, the first frame, carries the grant.
              active.streamInput = message.input === true;
            }
            setStreamError('');
            await active.apply(message.terminal, current);
          } else if (message?.type === 'error') {
            answered = true;
            setRefreshing(false);
            // The close that follows decides whether to resume or stop.
            if (message.source === 'input') stopInput(responseText(message));
            else {
              rejected = message.outcome === 'rejected';
              pause();
              setStreamError(responseText(message));
            }
          }
        });
      });
      ws.addEventListener('close', ({ code }) => {
        enqueue(() => {
          const deadLink = code === brokenCode && opened.unanswered;
          if (stream !== opened) {
            // Refresh or a hidden page released it, and its last keys did not get out.
            if (deadLink && session.current === active) gate.tell();
            return;
          }
          stream = null;
          if (controller.signal.aborted) return;
          setRefreshing(false);
          // A planned rollover keeps taking what the user types and sends it once the
          // next stream has caught up. Any other close, also of that next stream, pauses
          // input until a frame arrives.
          if (code === 1001 && active.accepting && !active.holding) hold();
          else dropUnsent({ cut: code !== 1001 && code !== 4409, deadLink }); // targetGone() judges the latter.
          if (firstFrameAt !== null && elapsedMs() - firstFrameAt >= stableStreamMs) retries = 0;
          if (code === 4409) active.targetGone();
          else if (code === 4401) opened.unauthenticated();
          else if (pollCodes.has(code) || (!answered && !streamed && !retryCodes.has(code))) poll();
          else if (rejected) retryTimer = setTimeout(connect, rejectedRetryMs);
          // Failures that keep repeating (a long outage, or a peer that cannot hold
          // reads and fails each stream soon after its first frame) poll instead.
          else if (retries >= maxResumeAttempts) poll();
          else retryTimer = setTimeout(connect, Math.min(maxRetryMs, 500 * 2 ** retries++));
        });
      });
    }
    // A hidden page releases its stream; a foreground return resumes it, or retries a
    // waiting stream, at once.
    const unsubscribe = env.visibility.subscribe(() => {
      if (env.visibility.isHidden()) {
        if (retryTimer) {
          clearTimeout(retryTimer);
          retryTimer = null;
          resumeOnShow = true;
        }
        const open = stream;
        if (open) {
          stream = null;
          dropUnsent();
          open.ws.close();
          resumeOnShow = true;
        }
      } else if (resumeOnShow || retryTimer) {
        resumeOnShow = false;
        retries = 0;
        connect();
      }
    });
    active.reconnect = () => {
      setRefreshing(true);
      if (active.polling) {
        refreshRef.current().then(() => {
          if (session.current === active) setRefreshing(false);
        });
        return;
      }
      const previous = stream;
      stream = null;
      previous?.ws.close();
      retries = 0;
      connect();
    };

    let timer = null;
    let lastWrite = -Infinity;
    let streamTimer = null;
    let lastStreamSend = -Infinity;
    function encode(item) {
      if (item.terminalKey) return item.terminalKey;
      const encoded = btoa(item.bytes);
      return item.mouse ? { mouse: encoded } : encoded;
    }
    function scheduleWrite() {
      if (!active.accepting || active.holding) return;
      // Quick keys keep their route, after the input queued ahead of them.
      while (active.streamInput && stream?.ws.readyState === socketOpen && !active.sending && active.queue[0]?.key === undefined && active.queue.length) {
        const wait = lastStreamSend + minStreamGapMs - elapsedMs();
        if (wait > 0) {
          streamTimer ??= setTimeout(() => {
            streamTimer = null;
            scheduleWrite();
          }, wait);
          return;
        }
        lastStreamSend = elapsedMs();
        const item = active.queue.shift();
        if (!item.mouse) {
          streamedAt = lastStreamSend;
          typedAt = endsLine(item) ? -Infinity : lastStreamSend;
          stream.unanswered = true;
        }
        stream.ws.send(JSON.stringify({ type: 'input', data: encode(item) }));
      }
      if (active.sending || timer || !active.queue.length) return;
      timer = setTimeout(writeNext, Math.max(0, lastWrite + minWriteGapMs - elapsedMs()));
    }
    async function writeNext() {
      timer = null;
      if (!active.accepting || active.holding || !active.queue.length) return;
      active.sending = true;
      lastWrite = elapsedMs();
      const item = active.queue.shift();
      if (!item.mouse) {
        posting = !endsLine(item);
        typedAt = posting ? lastWrite : -Infinity;
      }
      const key = item.key !== undefined;
      const body = key ? { keys: [item.key] } : { data: encode(item) };
      try {
        const r = await env.api.post(key ? '/api/agent/keys' : '/api/agent/term/input',
          { agent: target, ...body }, { signal: controller.signal });
        if (controller.signal.aborted) return;
        if (!r.ok || r.data?.response?.outcome !== 'ok') {
          stopInput(r.ok ? responseText(r.data?.response) : describeError(r));
          if (r.status === 409 || r.data?.response?.outcome === 'target_changed') onTargetGoneRef.current();
        } else if (active.polling) {
          // Read the echo now instead of at the next poll.
          refreshRef.current({ afterInflight: true });
        }
      } finally {
        active.sending = false;
        posting = false;
        if (!controller.signal.aborted) scheduleWrite();
      }
    }
    active.quickKey = (key) => {
      if (!gate.admits(active.accepting, key === 'esc')) return;
      follow();
      active.queue.push({ key });
      scheduleWrite();
    };
    function send(bytes, mouse) {
      // Pointer reports, and the arrow keys a wheel turn stands for, are not typing.
      if (mouse || wheeling ? !active.accepting : !gate.admits(active.accepting)) return;
      // xterm emits the whole paste, including both paste markers, in one event.
      if (bytes.length > maxInputBytes) {
        setSizeWarning('Input exceeds the 16 KiB limit. Send a smaller paste.');
        return;
      }
      if (!bytes.length) return;
      if (!mouse) follow();
      setSizeWarning('');
      const chunk = String.fromCharCode(...bytes);
      const last = active.queue.at(-1);
      // The host records a standalone Enter as an agent submission boundary.
      if (last?.mouse === mouse && last.bytes !== '\r' && chunk !== '\r' && last.bytes.length + chunk.length <= maxInputBytes) last.bytes += chunk;
      else active.queue.push({ bytes: chunk, mouse });
      scheduleWrite();
    }
    // A key still held down from before the focus came here, or from a copy, is not typing.
    let heldOver = true;
    let copiedTimer = null;
    const { textarea } = term;
    textarea.addEventListener('focus', () => {
      heldOver = true;
      setTyping(true);
    }, { signal: controller.signal });
    textarea.addEventListener('blur', () => setTyping(false), { signal: controller.signal });
    textarea.addEventListener('compositionupdate', gate.extend, { signal: controller.signal });
    // Every copy of the selection ends here, after xterm has filled the clipboard. Without
    // the selection, the next Ctrl+C interrupts again.
    host.current.addEventListener('copy', () => {
      if (!term.hasSelection()) return;
      term.clearSelection();
      textarea.value = ''; // xterm leaves the copied text here, where it would hide the next composed text.
      heldOver = true;
      setCopied(true);
      clearTimeout(copiedTimer);
      copiedTimer = setTimeout(() => setCopied(false), copiedMs);
    }, { signal: controller.signal });
    term.attachCustomKeyEventHandler((event) => {
      if (event.type === 'keydown') {
        if (event.repeat && heldOver) {
          event.preventDefault();
          return false;
        }
        heldOver = false;
        if (isLeave(event)) {
          event.preventDefault();
          leaveTerminal();
          return false;
        }
        // The browser copies xterm's selection, except on Apple devices, whose copy key is Cmd+C.
        if (!APPLE && isInterrupt(event) && term.hasSelection()) return false;
      }
      const terminalKey = negotiatedKey(event);
      if (!terminalKey) return true;
      event.preventDefault();
      if (gate.admits(active.accepting, isInterrupt(event) || event.key === 'Escape')) {
        follow();
        active.queue.push({ terminalKey });
        scheduleWrite();
      }
      return false;
    });
    term.onData((text) => send(new TextEncoder().encode(text), false));
    term.onBinary((text) => send(Uint8Array.from(text, (c) => c.charCodeAt(0)), true));
    if (resumed && before?.id === target.id && before.kind === target.kind) {
      textarea.focus({ preventScroll: true });
      if (before.lost === 'burst') gate.lose();
      else if (before.lost) setLost(lostNow = before.lost);
    }
    before = null;
    connect();
    return () => {
      before = { id: target.id, kind: target.kind, lost: keysInDoubt() ? 'burst' : lostNow };
      active.accepting = false;
      active.queue.length = 0;
      session.current = null;
      clearTimeout(timer);
      clearTimeout(streamTimer);
      clearTimeout(retryTimer);
      clearTimeout(holdTimer);
      gate.stop();
      clearTimeout(copiedTimer);
      unsubscribe();
      controller.abort();
      const open = stream;
      stream = null;
      open?.ws.close();
      observer.disconnect();
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter((sheet) => sheet !== layout);
      term.dispose();
    };
  }, []);

  useLayoutEffect(() => { session.current.term.textarea.tabIndex = desktop ? -1 : 0; }, [desktop]);
  useLayoutEffect(() => {
    setDim(false);
    if (phase !== 'paused') return undefined;
    const timer = setTimeout(() => setDim(true), dimDelayMs);
    return () => clearTimeout(timer);
  }, [phase]);

  const response = state?.data?.response;
  const trouble = warning || streamError || (state?.error ? describeError(state.error) : response && response.outcome !== 'ok' && responseText(response));
  const error = trouble || sizeWarning;
  function reconnect() {
    const active = session.current;
    active.uncertain = false;
    active.gate.reset();
    setWarning('');
    active.reconnect();
  }
  const status = terminalStatus({ phase, trouble: !!trouble, lost, copied, typing, desktop, wide });
  // The way in leaves the page while the terminal takes no input. Its focus stays beside it
  // and returns with it.
  const wayInHadFocus = document.activeElement?.id === 'term-type';
  const wayInWaits = useRef(false);
  useLayoutEffect(() => {
    if (!status.wayIn && wayInHadFocus && document.activeElement === document.body) {
      feedback.current.focus({ preventScroll: true });
      wayInWaits.current = true;
    } else if (status.wayIn) {
      if (wayInWaits.current && document.activeElement === feedback.current) document.getElementById('term-type').focus({ preventScroll: true });
      wayInWaits.current = false;
    }
  }, [!status.wayIn]);
  // The black area below or beside the output belongs to the terminal.
  function onEmptyClick(event) {
    if (desktop && event.target === event.currentTarget) session.current?.term.focus();
  }
  // A quick key pressed with the mouse gives the focus back to the terminal it came from,
  // or else to the row of keys: Enter or Space would press the focused button again.
  const pressedFromTerminal = useRef(false);
  function quickKey(key, event) {
    session.current?.quickKey(key);
    if (!event.detail || !window.matchMedia('(pointer: fine)').matches) return;
    if (pressedFromTerminal.current) session.current?.term.focus();
    else keyArea.current.focus({ preventScroll: true });
  }
  function toggleReadable() {
    readableChoice = !readable;
    readableRef.current = readableChoice;
    setReadable(readableChoice);
    session.current?.fit();
  }
  return html`<div class="screen-panel">
    <div class="screen-feedback" role="region" aria-label="Terminal status" tabindex="0" ref=${feedback}>
      <div class="screen-status">
        <div class=${cx('screen-state', lost && 'screen-lost')}>
          <span id="term-state" role="status">${status.text || status.hint ? html`<span key=${status.busy ? 'busy' : 'said'} class=${status.busy ? 'screen-busy' : null}>
            ${status.busy && desktop ? html`<span class="spinner" aria-hidden="true"></span>` : null}${status.text}${status.hint
              ? html`${status.text ? ' ' : null}<span class="screen-hint">${status.hint}</span>` : null}</span>` : null}</span>
          ${status.wayIn ? html`<button class="button" type="button" id="term-type" title="F6 leaves the terminal"
            onClick=${() => session.current?.term.focus()}>${status.wayIn}</button>` : null}
        </div>
        <div class="screen-controls">
          <button class="link-button" type="button" aria-busy=${refreshing ? 'true' : null} onClick=${reconnect}>${warning ? 'Reconnect' : 'Refresh'}</button>
          ${tight ? html`<button class="link-button" type="button" id="term-text-size" onClick=${toggleReadable}>${readable ? 'Fit width' : 'Larger text'}</button>` : null}
          ${onAllKeys ? html`<button class="link-button" type="button" id="term-all-keys" aria-controls="detail-inspector"
            aria-expanded=${String(allKeysShown)} aria-disabled=${allKeysBlocked ? 'true' : null} onClick=${onAllKeys}>All ${QUICK_KEYS.length} keys →</button>` : null}
        </div>
      </div>
      ${error ? html`<${Banner} tone="error">${error}<//>` : null}
    </div>
    <div class=${cx('screen-scroll', dim && 'screen-dim')} onClick=${onEmptyClick}><div class="term-stage" ref=${stage}><div class="term-host" ref=${host}></div></div></div>
    <div class="screen-keys" role="region" aria-label="Terminal quick keys" tabindex="0" ref=${keyArea}
      onMouseDown=${() => { pressedFromTerminal.current = document.activeElement === session.current?.term.textarea; }}>
      <${QuickKeys} keys=${env.config.quick_keys} disabled=${!ready} onKey=${quickKey} />
    </div>
  </div>`;
}
