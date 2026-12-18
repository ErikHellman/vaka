/**
 * Vaka session replay: records the page with rrweb (DOM snapshots and changes, not video) and
 * uploads it in compressed segments linked to the session, so a crash can be watched in the
 * dashboard and read step by step by agents over MCP.
 *
 *   import * as Vaka from '@hellsoft/vaka-browser';
 *   import { startReplay } from '@hellsoft/vaka-browser/replay';
 *   Vaka.init({ key: 'vk_...', endpoint: 'https://vaka.example.com' });
 *   startReplay(); // only sessions with an error are uploaded (the last 60 s before it, then the rest)
 *
 * Privacy defaults: all text and every input is masked (shown as ***), images, video, canvas and
 * iframes are blocked. Reveal safe text with `data-vaka-unmask`, drop an element with
 * `data-vaka-block`. Passwords, emails, phone and card fields stay masked even when unmasked.
 * The project must also have replay turned on in Vaka; otherwise the server refuses the upload
 * and recording stops.
 */
import { record } from '@rrweb/record';
import { _internal, sessionId } from './index';

export interface ReplayOptions {
  /** Fraction of sessions recorded from the start and uploaded in full, 0..1 (default 0). */
  sessionSampleRate?: number;
  /**
   * Fraction of the other sessions that keep the last 60 s in memory and upload it when an
   * error is captured, then record the rest of the session, 0..1 (default 1).
   */
  errorSampleRate?: number;
  /** Mask all text; use `data-vaka-unmask` to reveal parts (default true). */
  maskAllText?: boolean;
  /** Block images, video, audio, canvas and iframes (default true). */
  blockMedia?: boolean;
  /** Longest recording per session in minutes (default 60). */
  maxMinutes?: number;
}

type Mode = 'buffer' | 'session';
type RecordFn = typeof record;
type Ev = { type: number; timestamp: number; data?: unknown };

const SEGMENT_MS = 10_000;
const SEGMENT_BYTES = 1_000_000;
const BUFFER_MS = 60_000;
const STATE_KEY = 'vaka_replay';
const SENSITIVE_TYPES = ['password', 'email', 'tel'];
const MASK_INPUTS = {
  color: true, date: true, 'datetime-local': true, email: true, month: true, number: true, range: true, search: true,
  tel: true, text: true, time: true, url: true, week: true, textarea: true, select: true, password: true, hidden: true,
};
const SENSITIVE_NAME = /pass|pwd|card|cc-|cvc|cvv|iban|ssn|secret|token|otp|one-time/i;

let recordImpl: RecordFn = record;
let stopFn: (() => void) | undefined;
let unhooks: (() => void)[] = [];
let mode: Mode | undefined;
let rid: string | undefined;
let segment = 0;
let trigger: 'error' | 'session' | 'manual' = 'session';
let pending: Ev[] = [];
let pendingBytes = 0;
// Buffer mode keeps two checkouts so at least BUFFER_MS of history with a full snapshot is kept.
let prevChunk: Ev[] = [];
let startedAt = 0;
let flushTimer: ReturnType<typeof setInterval> | undefined;
let opts: Required<ReplayOptions> = defaults({});
let lastMutation = 0;
let clicks: { node: number; t: number }[] = [];
let sending: Promise<void> = Promise.resolve();
let onHide: (() => void) | undefined;

function defaults(o: ReplayOptions): Required<ReplayOptions> {
  const d: Required<ReplayOptions> = { sessionSampleRate: 0, errorSampleRate: 1, maskAllText: true, blockMedia: true, maxMinutes: 60 };
  for (const k of Object.keys(o) as (keyof ReplayOptions)[]) {
    if (o[k] !== undefined) (d as Record<string, unknown>)[k] = o[k];
  }
  return d;
}

function log(...a: unknown[]) {
  if (_internal.config()?.debug && typeof console !== 'undefined') console.log('[vaka replay]', ...a);
}

function uuid(): string {
  const c = (globalThis as { crypto?: Crypto }).crypto;
  if (c && typeof c.randomUUID === 'function') return c.randomUUID();
  return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (ch) => {
    const r = (Math.random() * 16) | 0;
    return (ch === 'x' ? r : (r & 0x3) | 0x8).toString(16);
  });
}

interface Saved {
  rid: string;
  segment: number;
  mode: Mode;
  trigger: 'error' | 'session' | 'manual';
  off?: boolean;
  startedAt: number;
}

function load(): Saved | undefined {
  try {
    const raw = globalThis.sessionStorage?.getItem(STATE_KEY);
    return raw ? (JSON.parse(raw) as Saved) : undefined;
  } catch {
    return undefined;
  }
}

function save(extra: Partial<Saved> = {}) {
  if (!rid || !mode) return;
  try {
    globalThis.sessionStorage?.setItem(STATE_KEY, JSON.stringify({ rid, segment, mode, trigger, startedAt, ...extra }));
  } catch {
    /* storage blocked */
  }
}

function sensitive(el: HTMLElement | null): boolean {
  if (!el) return true;
  const type = (el.getAttribute('type') || '').toLowerCase();
  const ac = (el.getAttribute('autocomplete') || '').toLowerCase();
  return SENSITIVE_TYPES.includes(type) || SENSITIVE_NAME.test(ac) || SENSITIVE_NAME.test(el.getAttribute('name') || '') || SENSITIVE_NAME.test(el.id || '');
}

function unmasked(el: HTMLElement | null): boolean {
  return !!el && typeof el.closest === 'function' && !!el.closest('[data-vaka-unmask]');
}

const stars = (t: string) => t.replace(/\S/g, '*');

/** Start recording. Call after `init()`. */
export function startReplay(options: ReplayOptions = {}): void {
  if (stopFn) return;
  const cfg = _internal.config();
  if (!cfg) {
    if (typeof console !== 'undefined') console.warn('[vaka] startReplay needs init() first');
    return;
  }
  if (cfg.automation) {
    if (cfg.debug && typeof console !== 'undefined') console.log('[vaka] replay off in an automated browser');
    return;
  }
  opts = defaults(options);
  const sid = sessionId();
  const saved = load();
  if (saved && saved.off && saved.rid === sid) return; // refused by the server for this session
  if (saved && saved.rid === (sid || saved.rid) && Date.now() - saved.startedAt < opts.maxMinutes * 60_000) {
    // Same session on a new page: keep the replay going.
    ({ rid, segment, mode, trigger, startedAt } = saved);
  } else {
    rid = sid || uuid();
    segment = 0;
    startedAt = Date.now();
    if (Math.random() < opts.sessionSampleRate) {
      mode = 'session';
      trigger = 'session';
    } else if (Math.random() < opts.errorSampleRate) {
      mode = 'buffer';
      trigger = 'error';
    } else {
      log('not sampled');
      return;
    }
  }
  save();
  pending = [];
  pendingBytes = 0;
  prevChunk = [];
  const blocked = opts.blockMedia ? 'img,picture,video,audio,canvas,iframe,object,embed,[data-vaka-block]' : '[data-vaka-block]';
  stopFn =
    recordImpl({
      emit: (e: Ev, isCheckout?: boolean) => onEvent(e, !!isCheckout),
      checkoutEveryNms: mode === 'buffer' ? BUFFER_MS / 2 : undefined,
      // Every input type; rrweb's `maskAllInputs: true` leaves hidden inputs (CSRF tokens, ids) in the clear.
      maskInputOptions: MASK_INPUTS as Record<string, boolean>,
      maskInputFn: (text: string, el: HTMLElement) => (unmasked(el) && !sensitive(el) ? text : stars(text)),
      maskTextSelector: opts.maskAllText ? '*' : '[data-vaka-mask]',
      maskTextFn: (text: string, el: HTMLElement | null) => (opts.maskAllText && unmasked(el) ? text : stars(text)),
      blockSelector: blocked,
      recordCanvas: false,
      collectFonts: false,
      inlineImages: false,
      slimDOMOptions: 'all',
      sampling: { mousemove: 100, scroll: 150, input: 'last' },
    } as Parameters<RecordFn>[0]) || undefined;
  if (!stopFn) return;
  unhooks.push(_internal.onBreadcrumb((b) => onCrumb(b)));
  unhooks.push(_internal.onError(({ eventId, error }) => onError(eventId, error)));
  flushTimer = setInterval(() => {
    if (mode === 'session') void flushSegment(false);
    if (Date.now() - startedAt > opts.maxMinutes * 60_000) stopReplay();
  }, SEGMENT_MS);
  if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
    onHide = () => {
      if (document.visibilityState === 'hidden' && mode === 'session') void flushSegment(true);
    };
    document.addEventListener('visibilitychange', onHide);
    const onClick = (ev: Event) => trackClick(ev);
    document.addEventListener('click', onClick, true);
    unhooks.push(() => {
      document.removeEventListener('visibilitychange', onHide as () => void);
      document.removeEventListener('click', onClick, true);
    });
  }
  log('recording', mode, rid);
}

/** Stop recording and send what is pending. */
export function stopReplay(): void {
  if (!stopFn) return;
  if (mode === 'session') void flushSegment(true);
  stopFn();
  stopFn = undefined;
  for (const u of unhooks) u();
  unhooks = [];
  if (flushTimer) clearInterval(flushTimer);
  flushTimer = undefined;
  mode = undefined;
}

/** The id of the replay being recorded (normally the session id), or undefined. */
export function replayId(): string | undefined {
  return stopFn ? rid : undefined;
}

/** Upload the buffered history now and keep recording the whole session, as if an error happened. */
export function flushReplay(): Promise<void> {
  if (!stopFn) return Promise.resolve();
  if (mode === 'buffer') {
    trigger = 'manual';
    switchToSession();
  }
  return flushSegment(false);
}

function onEvent(e: Ev, isCheckout: boolean) {
  if (mode === 'buffer' && isCheckout) {
    prevChunk = pending;
    pending = [];
    pendingBytes = 0;
  }
  if (e.type === 3 && (e.data as { source?: number })?.source === 0) lastMutation = e.timestamp;
  // rrweb's Meta event carries the full page URL; keep the #fragment on the device like every other item.
  const meta = e.type === 4 ? (e.data as { href?: unknown } | undefined) : undefined;
  if (meta && typeof meta.href === 'string') e = { ...e, data: { ...meta, href: _internal.scrubUrl(meta.href) } };
  pending.push(e);
  // Size estimate without serializing every event: full snapshots dominate.
  pendingBytes += e.type === 2 ? 200_000 : 200;
  if (mode === 'session' && pendingBytes > SEGMENT_BYTES) void flushSegment(false);
}

function custom(tag: string, payload: unknown) {
  try {
    ((recordImpl as Partial<RecordFn>).addCustomEvent || record.addCustomEvent)(tag, payload);
  } catch {
    /* not recording */
  }
}

function onCrumb(b: { category?: string; message?: string; level?: string; data?: Record<string, unknown> }) {
  if (b.category === 'ui.click' || b.category === 'error') return;
  const data = b.category === 'navigation' && typeof location !== 'undefined' ? { ...(b.data || {}), to: _internal.scrubUrl(location.href) } : b.data;
  custom('vaka.breadcrumb', { category: b.category, message: b.message, level: b.level, data });
}

function onError(eventId: string, error: unknown) {
  const e = error as { name?: string; message?: string } | undefined;
  custom('vaka.error', { event_id: eventId, type: (e && e.name) || 'Error', value: String((e && e.message) || error || '').slice(0, 500) });
  if (mode === 'buffer') {
    switchToSession();
    void flushSegment(false);
  }
}

function switchToSession() {
  pending = prevChunk.concat(pending);
  prevChunk = [];
  mode = 'session';
  save();
  // Full snapshots from now on only when the page changes a lot; rrweb keeps mutations.
  log('error: uploading the buffer and recording the rest of the session');
}

function nodeId(target: EventTarget | null): number {
  try {
    return ((recordImpl as Partial<RecordFn>).mirror || record.mirror).getId(target as Node);
  } catch {
    return -1;
  }
}

function trackClick(ev: Event) {
  const target = ev.target as HTMLElement | null;
  const node = nodeId(target);
  const t = Date.now();
  clicks = clicks.filter((c) => t - c.t < 1000);
  clicks.push({ node, t });
  const same = clicks.filter((c) => c.node === node).length;
  if (same === 3) custom('vaka.rage_click', { node_id: node, count: same });
  const el = target && typeof target.closest === 'function' ? target.closest('a,button,[role="button"]') : null;
  if (el && same === 1) {
    const href = typeof location !== 'undefined' ? location.href : '';
    setTimeout(() => {
      const moved = typeof location !== 'undefined' && location.href !== href;
      if (!moved && lastMutation < t) custom('vaka.dead_click', { node_id: nodeId(el) });
    }, 1000);
  }
}

async function gzip(text: string): Promise<BodyInit> {
  const CS = (globalThis as { CompressionStream?: typeof CompressionStream }).CompressionStream;
  if (!CS) return text;
  try {
    const stream = new Blob([text]).stream().pipeThrough(new CS('gzip'));
    return await new Response(stream).blob();
  } catch {
    return text;
  }
}

function flushSegment(hiding: boolean): Promise<void> {
  if (!pending.length || !rid) return sending;
  const cfg = _internal.config();
  if (!cfg) return sending;
  // A new session (30 min idle) gets its own replay.
  const sid = sessionId();
  if (sid && sid !== rid) {
    const o = opts;
    stopReplay();
    startReplay(o);
    return sending;
  }
  const events = pending;
  pending = [];
  pendingBytes = 0;
  const seg = segment++;
  save();
  const body = JSON.stringify({
    replay_id: rid,
    session_id: sid || '',
    segment: seg,
    trigger,
    release: cfg.release,
    environment: cfg.environment,
    user_id: cfg.userId,
    events,
  });
  const url = `${cfg.endpoint}/ingest/v1/replay?key=${encodeURIComponent(cfg.key)}`;
  sending = sending
    .then(() => gzip(body))
    .then((payload) => {
      const size = typeof payload === 'string' ? payload.length : (payload as Blob).size;
      return fetch(url, { method: 'POST', headers: { 'Content-Type': 'text/plain' }, body: payload, keepalive: hiding && size < 60_000 });
    })
    .then((r) => {
      if (r.status === 403 || r.status === 401) {
        log('replay refused by the server; stopping');
        save({ off: true });
        stopReplay();
      } else {
        log('sent segment', seg, r.status);
      }
    })
    .catch(() => log('segment upload failed'));
  return sending;
}

/** For tests: replace the recorder and reset state. */
export function _setRecorder(r: RecordFn | undefined): void {
  if (stopFn) stopReplay();
  recordImpl = r || record;
  rid = undefined;
  segment = 0;
  pending = [];
  prevChunk = [];
  sending = Promise.resolve();
  try {
    globalThis.sessionStorage?.removeItem(STATE_KEY);
  } catch {
    /* storage blocked */
  }
}
