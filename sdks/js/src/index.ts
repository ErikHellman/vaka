/**
 * Vaka browser SDK: crash reporting and cookieless analytics.
 *
 *   import * as Vaka from '@hellsoft/vaka-browser';
 *   Vaka.init({ key: 'vk_...', endpoint: 'https://vaka.example.com', release: '1.2.3' });
 *   Vaka.track('signup', { plan: 'pro' });
 *   Vaka.captureFeedback({ message: 'The export button does nothing' });
 *
 * The feedback widget (button, dialog, screenshots, crash prompt) is a separate import:
 * `@hellsoft/vaka-browser/feedback`.
 */
import { parseStack, Frame } from './stack';
import { installAutocapture, AutocaptureOptions } from './autocapture';
import { MetricsAggregator, type MetricOptions } from './metrics';
import { installEngagement, type Engagement } from './engagement';

export type { Frame, AutocaptureOptions, MetricOptions };
export type { MetricTags } from './metrics';
export type Level = 'fatal' | 'error' | 'warning' | 'info';
export type Props = Record<string, string | number | boolean | null | undefined>;

export interface Options {
  /** Project ingest key (vk_...). */
  key: string;
  /** Vaka server URL, e.g. https://vaka.example.com */
  endpoint: string;
  /** App version; must match the release used when uploading source maps. */
  release?: string;
  environment?: string;
  /** Send a pageview on load and on SPA navigation (default true). */
  autoPageviews?: boolean;
  /**
   * Treat hash changes as navigation (default false). Unless this is set, the `#fragment` is removed
   * from every URL the SDK sends, since apps often keep secrets (keys, tokens) there.
   */
  hashRouting?: boolean;
  /** Capture uncaught errors and unhandled rejections (default true). */
  captureErrors?: boolean;
  /** Record breadcrumbs for clicks, navigation, console and fetch requests (default true). */
  breadcrumbs?: boolean;
  /**
   * Group events and errors of one visit (per browser tab, ends after 30 minutes of inactivity) under a
   * session id kept in sessionStorage, so timelines before a crash can be rebuilt (default true).
   */
  sessions?: boolean;
  /**
   * Keep a random visitor id in a long-lived first-party cookie and send it with every item, so the
   * same browser counts as one visitor across days and Vaka can tell new from returning visitors
   * (default false: cookieless, the visitor id rotates daily). Pass an object to set the cookie's
   * lifetime, domain (e.g. `.example.com` to share it across subdomains) or name. This sets a cookie,
   * so in the EU you may need the visitor's consent first: init without it and call
   * `enableCookies()` once consent is given.
   */
  cookie?: boolean | CookieOptions;
  /**
   * Fraction of page loads to trace, 0..1 (default 0: no tracing). Traced page loads send a
   * `pageload` span, an `http.client` span per fetch and a `web.vitals` span (LCP, INP, CLS, FCP,
   * TTFB) when the page is hidden. Errors carry the current trace id.
   */
  tracesSampleRate?: number;
  /**
   * Add a W3C `traceparent` header to fetch requests whose URL starts with one of these
   * (default: same-origin requests only). Your backend can continue the trace with it.
   */
  tracePropagationTargets?: (string | RegExp)[];
  /**
   * Load feature flags on init (default false). Evaluated flags are attached to every event,
   * error and session as `flags` so Vaka can split health and conversion by variant.
   */
  flags?: boolean;
  /** Stable id for flag bucketing when the user is not identified (default: the session id). */
  distinctId?: string;
  /**
   * Send `$rage_click`, `$dead_click`, `$outbound`, `$download` and `$form_submit` events with the
   * element's selector (default true). Never reads form field values. Pass an object to turn single
   * signals off, or false for none.
   */
  autocapture?: boolean | AutocaptureOptions;
  /**
   * Measure how long each page is visible and focused, and send it as a `$engagement` event when
   * the page is hidden or the app navigates (default true). Vaka uses it for time on page, session
   * duration and bounce rate.
   */
  engagement?: boolean;
  /** Fraction of error events to send, 0..1 (default 1). */
  errorSampleRate?: number;
  /** Don't send anything from localhost (default false). */
  ignoreLocalhost?: boolean;
  /** Modify or drop (return null) an item before it is sent. */
  beforeSend?: (item: Item) => Item | null;
  /** How often aggregated custom metrics are sent (default 10000 ms). They are also sent on flush() and when the page is hidden. */
  metricsFlushIntervalMs?: number;
  /** Log SDK activity to the console. */
  debug?: boolean;
}

export interface CookieOptions {
  /** Cookie name (default `vaka_vid`). */
  name?: string;
  /** Lifetime in days, renewed on every page load (default 365). */
  days?: number;
  /** Cookie domain, e.g. `.example.com` to share the visitor across subdomains (default: current host). */
  domain?: string;
}

export interface Breadcrumb {
  timestamp?: string;
  category?: string;
  message?: string;
  level?: Level;
  data?: Record<string, unknown>;
}

export interface Item {
  type: 'error' | 'event' | 'session' | 'span' | 'metric' | 'user' | 'group' | 'identify';
  [k: string]: unknown;
}

export interface CaptureContext {
  level?: Level;
  tags?: Record<string, string>;
  extra?: Record<string, unknown>;
  handled?: boolean;
  fingerprint?: string[];
}

const SDK = { name: 'vaka-browser', version: '0.9.1' };
const MAX_BREADCRUMBS = 50;
const FLUSH_MS = 5000;
const MAX_QUEUE = 20;

let opts: Required<Pick<Options, 'key' | 'endpoint'>> & Options;
let started = false;
let queue: Item[] = [];
let timer: ReturnType<typeof setTimeout> | undefined;
let crumbs: Breadcrumb[] = [];
let userId: string | undefined;
let groups: Record<string, string> = {};
let tags: Record<string, string> = {};
let lastUrl = '';
let backoffUntil = 0;
let disabled = false;
let lastEvent: string | undefined;
let unhandledListeners: ((eventId: string, error: unknown) => void)[] = [];
let aggregator: MetricsAggregator | undefined;
let metricsTimer: ReturnType<typeof setInterval> | undefined;
let engagement: Engagement | undefined;
/** `webdriver` or `headless` when the page runs in an automated browser (sent to the server, which drops such data). */
let automation = '';
/** Persistent visitor id from the opt-in cookie (sent as `anon_id`). */
let anonId: string | undefined;

function log(...a: unknown[]) {
  if (opts && opts.debug && typeof console !== 'undefined') console.log('[vaka]', ...a);
}

const now = () => new Date().toISOString();
const hasWindow = typeof window !== 'undefined';

type NavLike = { webdriver?: boolean; userAgent?: string; languages?: readonly string[] };

/**
 * Is this an automated browser (Puppeteer, Playwright, Selenium, Cypress, PhantomJS, headless Chrome)?
 * Returns `webdriver`, `headless` or ''. The server makes the final call and counts what it drops.
 */
export function _detectAutomation(nav: NavLike | undefined, win: Record<string, unknown> | undefined): string {
  if (nav && nav.webdriver === true) return 'webdriver';
  const ua = (nav && nav.userAgent) || '';
  if (/HeadlessChrome|PhantomJS|SlimerJS/.test(ua)) return 'headless';
  if (win && (win.callPhantom || win._phantom || win.__nightmare || win.Cypress || win.domAutomation || win.domAutomationController)) return 'headless';
  if (nav && Array.isArray(nav.languages) && nav.languages.length === 0 && /Chrome\//.test(ua)) return 'headless';
  return '';
}

function uuid(): string {
  const c = hasWindow ? window.crypto : undefined;
  if (c && 'randomUUID' in c) return (c as Crypto).randomUUID();
  return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (ch) => {
    const r = (Math.random() * 16) | 0;
    return (ch === 'x' ? r : (r & 0x3) | 0x8).toString(16);
  });
}

/** Initialize the SDK. Safe to call once; later calls are ignored. */
export function init(options: Options): void {
  if (started) return;
  if (!options || !options.key || !options.endpoint) {
    if (typeof console !== 'undefined') console.warn('[vaka] init needs { key, endpoint }');
    return;
  }
  opts = { autoPageviews: true, captureErrors: true, breadcrumbs: true, errorSampleRate: 1, environment: 'production', metricsFlushIntervalMs: 10000, ...options };
  opts.endpoint = opts.endpoint.replace(/\/+$/, '');
  started = true;
  automation = _detectAutomation(typeof navigator !== 'undefined' ? (navigator as NavLike) : undefined, hasWindow ? (window as unknown as Record<string, unknown>) : undefined);
  if (automation) log('automated browser detected:', automation);
  aggregator = new MetricsAggregator(log);
  metricsTimer = setInterval(flushMetrics, opts.metricsFlushIntervalMs!);
  (metricsTimer as { unref?: () => void }).unref?.();
  if (!hasWindow) return;
  if (opts.ignoreLocalhost && /^(localhost|127\.|\[::1\])/.test(location.hostname)) {
    disabled = true;
    log('disabled on localhost');
    return;
  }
  if (opts.cookie) enableCookies(opts.cookie === true ? undefined : opts.cookie);
  if ((opts.tracesSampleRate ?? 0) > 0 && Math.random() < (opts.tracesSampleRate ?? 0)) installTracing();
  if (opts.flags) loadFlags().catch(() => undefined);
  if (opts.captureErrors) installErrorHandlers();
  if (opts.breadcrumbs) installBreadcrumbs();
  if (opts.autoPageviews) installPageviews();
  if (opts.autocapture !== false) startAutocapture();
  if (opts.engagement !== false) engagement = installEngagement(window, document);
  const flushOnHide = () => {
    sendEngagement();
    flush(true);
  };
  window.addEventListener('pagehide', flushOnHide);
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') flushOnHide();
  });
  log('initialized', opts.endpoint);
}

/** Record a pageview. Called automatically unless autoPageviews is false. */
export function pageview(url?: string, props?: Props): void {
  if (!hasWindow) return;
  const href = url || location.href;
  sendEngagement();
  enqueue({
    type: 'event',
    name: 'pageview',
    url: href,
    referrer: lastUrl ? '' : document.referrer || '',
    props: clean(props),
    ...common(),
  });
  lastUrl = href;
}

/** Send the engaged time on the current page (since the last report) as `$engagement`. */
function sendEngagement() {
  if (!engagement || !lastUrl || disabled) return;
  const ms = engagement.take();
  if (ms > 0) enqueue({ type: 'event', name: '$engagement', url: lastUrl, props: { engaged_ms: ms }, ...common() });
}

/** Record a custom event. */
export function track(name: string, props?: Props): void {
  if (!name) return;
  enqueue({ type: 'event', name, url: hasWindow ? location.href : undefined, props: clean(props), ...common() });
}

/**
 * Opt-in user identification. Pass null to clear (e.g. on logout). Links this visitor's earlier
 * anonymous activity to the user, so funnels and retention count one person.
 */
export function identify(id: string | null): void {
  const changed = (id || undefined) !== userId;
  userId = id || undefined;
  if (changed && userId && started) enqueue({ type: 'identify', user_id: userId, anon_id: anonId, timestamp: now() });
  if (changed && started && opts.flags) loadFlags().catch(() => undefined);
}

export type ProfileValue = string | number | boolean | null;

export interface UserUpdate {
  /** Overwrite these properties (null removes one). */
  set?: Record<string, ProfileValue>;
  /** Set only properties that have no value yet. */
  setOnce?: Record<string, ProfileValue>;
  /** Remove these properties. */
  unset?: string[];
  /** Add to numeric properties (negative subtracts). */
  increment?: Record<string, number>;
}

function profileOps(u: UserUpdate) {
  return { set: u.set, set_once: u.setOnce, unset: u.unset, increment: u.increment, timestamp: now() };
}

/** Update the identified user's profile. Ignored until identify() was called. */
export function updateUser(update: UserUpdate): void {
  if (!started || !userId) return log('updateUser ignored: call identify() first');
  enqueue({ type: 'user', user_id: userId, ...profileOps(update) });
}

/** Set properties on the identified user's profile, e.g. { plan: 'pro' }. */
export function setUserProperties(props: Record<string, ProfileValue>): void {
  updateUser({ set: props });
}

/**
 * Attach later events to a group (account) such as a company or workspace, and optionally set the
 * group's properties. Pass null as the id to leave the group.
 */
export function group(type: string, id: string | null, properties?: Record<string, ProfileValue>): void {
  if (!type) return;
  if (id == null || id === '') {
    delete groups[type];
    return;
  }
  groups[type] = String(id);
  if (started && properties && Object.keys(properties).length) {
    enqueue({ type: 'group', group_type: type, group_id: String(id), set: properties, timestamp: now() });
  }
}

export function setTag(key: string, value: string): void {
  tags[key] = String(value);
}

export function addBreadcrumb(b: Breadcrumb): void {
  const crumb = { timestamp: now(), level: 'info' as Level, ...b };
  crumbs.push(crumb);
  if (crumbs.length > MAX_BREADCRUMBS) crumbs = crumbs.slice(-MAX_BREADCRUMBS);
  notify(hooks.crumb, crumb);
}

/** Report a caught error. */
export function captureError(error: unknown, ctx: CaptureContext = {}): string | undefined {
  if (!started) return;
  if ((opts.errorSampleRate ?? 1) < 1 && Math.random() > (opts.errorSampleRate ?? 1)) return;
  const eventId = uuid();
  enqueue({
    type: 'error',
    event_id: eventId,
    timestamp: now(),
    platform: 'javascript',
    level: ctx.level || 'error',
    handled: ctx.handled !== false,
    exceptions: exceptionChain(error),
    breadcrumbs: crumbs.slice(),
    tags: { ...tags, ...(ctx.tags || {}) },
    contexts: ctx.extra ? { extra: ctx.extra } : undefined,
    fingerprint: ctx.fingerprint,
    url: hasWindow ? location.href : undefined,
    trace_id: trace?.id,
    ...common(),
  });
  notify(hooks.error, { eventId, error, handled: ctx.handled !== false });
  addBreadcrumb({ category: 'error', message: String((error as Error)?.message || error), level: 'error' });
  lastEvent = eventId;
  if (ctx.handled === false) {
    for (const cb of unhandledListeners) {
      try {
        cb(eventId, error);
      } catch {
        /* listener failed */
      }
    }
  }
  return eventId;
}

/** Id of the last error or message sent, e.g. to attach user feedback to it. */
export function lastEventId(): string | undefined {
  return lastEvent;
}

/** Called after an uncaught error or unhandled rejection was captured (used by the feedback widget's crash prompt). */
export function onUnhandledError(cb: (eventId: string, error: unknown) => void): () => void {
  unhandledListeners.push(cb);
  return () => {
    unhandledListeners = unhandledListeners.filter((x) => x !== cb);
  };
}

export interface Feedback {
  /** What the user wrote (required, at most 5000 characters). */
  message: string;
  /** Contact email, only when the user typed it. */
  email?: string;
  name?: string;
  /** The error event this feedback is about (see lastEventId()). */
  eventId?: string;
  /** widget, crash_prompt or api (default api). */
  source?: 'widget' | 'crash_prompt' | 'api';
  tags?: Record<string, string>;
  /** Up to 3 PNG, JPEG or WebP images, 5 MB each. */
  attachments?: Blob[];
}

export interface FeedbackResult {
  id: string;
  short_id: string;
}

/**
 * Send user feedback right away, with the current session, user, release, page and feature flags.
 * Resolves to the stored item's ids, or undefined when it could not be sent.
 */
export function captureFeedback(f: Feedback): Promise<FeedbackResult | undefined> {
  if (!started || disabled || typeof fetch === 'undefined' || !f || !f.message || !String(f.message).trim()) return Promise.resolve(undefined);
  const item: Record<string, unknown> = {
    type: 'feedback',
    id: uuid(),
    timestamp: now(),
    platform: 'javascript',
    message: String(f.message).slice(0, 5000),
    email: f.email && f.email.trim() ? f.email.trim() : undefined,
    name: f.name && f.name.trim() ? f.name.trim() : undefined,
    event_id: f.eventId,
    source: f.source || 'api',
    url: hasWindow ? location.href : undefined,
    tags: { ...tags, ...(f.tags || {}) },
    ...common(),
  };
  const final = prepare(item as Item);
  if (!final) return Promise.resolve(undefined);
  const headers: Record<string, string> = { 'X-Vaka-Key': opts.key, 'X-Vaka-SDK': `${SDK.name}/${SDK.version}` };
  let body: BodyInit;
  const files = (f.attachments || []).filter(Boolean).slice(0, 3);
  if (files.length && typeof FormData !== 'undefined') {
    const form = new FormData();
    form.append('feedback', JSON.stringify(final));
    files.forEach((b, i) => {
      const ext = b.type === 'image/png' ? 'png' : b.type === 'image/webp' ? 'webp' : 'jpg';
      form.append('screenshot', b, `screenshot-${i + 1}.${ext}`);
    });
    body = form;
  } else {
    headers['Content-Type'] = 'text/plain';
    body = JSON.stringify(final);
  }
  addBreadcrumb({ category: 'feedback', message: 'user feedback sent' });
  return origFetch(`${opts.endpoint}/ingest/v1/feedback`, { method: 'POST', headers, body })
    .then((r) => {
      if (r.status === 202) return r.json() as Promise<FeedbackResult>;
      log('feedback rejected', r.status);
      return undefined;
    })
    .catch((e: unknown) => {
      log('feedback failed', e);
      return undefined;
    });
}

/** Report a message as an error-like event. */
export function captureMessage(message: string, level: Level = 'info'): string | undefined {
  if (!started) return;
  const eventId = uuid();
  enqueue({ type: 'error', event_id: eventId, timestamp: now(), platform: 'javascript', level, message, breadcrumbs: crumbs.slice(), tags: { ...tags }, url: hasWindow ? location.href : undefined, ...common() });
  lastEvent = eventId;
  return eventId;
}

/** Send everything queued now. Returns when the request finished. */
export function flush(useBeacon = false): Promise<void> {
  flushMetrics();
  if (timer) {
    clearTimeout(timer);
    timer = undefined;
  }
  if (!queue.length || !started || disabled) return Promise.resolve();
  if (Date.now() < backoffUntil && !useBeacon) {
    schedule();
    return Promise.resolve();
  }
  const items = queue.splice(0, 1000);
  const body = JSON.stringify(automation ? { sdk: SDK, client: { automation }, items } : { sdk: SDK, items });
  const url = `${opts.endpoint}/ingest/v1/batch`;
  if (useBeacon && hasWindow && navigator.sendBeacon) {
    const ok = navigator.sendBeacon(`${url}?key=${encodeURIComponent(opts.key)}`, new Blob([body], { type: 'text/plain' }));
    if (ok) return Promise.resolve();
  }
  if (typeof fetch === 'undefined') return Promise.resolve();
  return origFetch(url, {
    method: 'POST',
    headers: { 'Content-Type': 'text/plain', 'X-Vaka-Key': opts.key },
    body,
    keepalive: body.length < 60000,
  })
    .then((r) => {
      if (r.status === 429 || r.status >= 500) {
        retry(items);
      } else if (r.status === 401) {
        disabled = true;
        log('ingest key rejected; disabling');
      } else {
        log('sent', items.length, 'items', r.status);
      }
    })
    .catch(() => retry(items));
}

function retry(items: Item[]) {
  backoffUntil = Date.now() + Math.min(300000, (backoffUntil > Date.now() ? (backoffUntil - Date.now()) * 2 : 5000));
  queue = items.concat(queue).slice(0, 500);
  schedule();
}

const SESSION_IDLE_MS = 30 * 60 * 1000;
let memSession: { id: string; last: number } | undefined;

/** The current visit's session id, rotated after 30 minutes without activity. */
export function sessionId(): string | undefined {
  if (!opts || opts.sessions === false) return undefined;
  const t = Date.now();
  let s = memSession;
  if (!s && hasWindow) {
    try {
      const raw = window.sessionStorage.getItem('vaka_sid');
      if (raw) s = JSON.parse(raw);
    } catch {
      /* storage blocked */
    }
  }
  if (!s || typeof s.id !== 'string' || t - s.last > SESSION_IDLE_MS) s = { id: uuid(), last: t };
  s.last = t;
  memSession = s;
  if (hasWindow) {
    try {
      window.sessionStorage.setItem('vaka_sid', JSON.stringify(s));
    } catch {
      /* storage blocked */
    }
  }
  return s.id;
}

const COOKIE_RE = /^[A-Za-z0-9_-]{8,64}$/;
let cookieOpts: CookieOptions | undefined;

function cookieName(): string {
  const n = cookieOpts?.name;
  return n && /^[A-Za-z0-9_-]+$/.test(n) ? n : 'vaka_vid';
}

function writeCookie(value: string, days: number) {
  if (typeof document === 'undefined') return;
  let c = `${cookieName()}=${value}; Path=/; Max-Age=${Math.round(days * 86400)}; SameSite=Lax`;
  const domain = cookieOpts?.domain;
  if (domain && /^\.?[A-Za-z0-9.-]+$/.test(domain)) c += `; Domain=${domain}`;
  if (typeof location !== 'undefined' && location.protocol === 'https:') c += '; Secure';
  try {
    document.cookie = c;
  } catch {
    /* cookies blocked */
  }
}

/**
 * Store a persistent visitor id in a first-party cookie (or reuse the one already there) and send it
 * with every item from now on, so returning visitors are recognised across days. Use this after the
 * visitor consents when you init without `cookie`. Returns the visitor id.
 */
export function enableCookies(options?: CookieOptions): string | undefined {
  if (typeof document === 'undefined') return undefined;
  cookieOpts = options || (opts && typeof opts.cookie === 'object' ? opts.cookie : undefined);
  const days = cookieOpts?.days && cookieOpts.days > 0 ? cookieOpts.days : 365;
  let id: string | undefined;
  try {
    const name = cookieName();
    for (const part of document.cookie.split(';')) {
      const i = part.indexOf('=');
      if (i > 0 && part.slice(0, i).trim() === name) id = part.slice(i + 1).trim();
    }
  } catch {
    /* cookies blocked */
  }
  if (!id || !COOKIE_RE.test(id)) id = uuid();
  writeCookie(id, days); // renew the expiry on every load
  anonId = id;
  log('visitor cookie', id);
  return id;
}

/**
 * Forget the persistent visitor: delete the cookie and go back to the cookieless, daily-rotating
 * visitor id (e.g. when the visitor withdraws consent).
 */
export function disableCookies(): void {
  if (anonId) writeCookie('', 0);
  anonId = undefined;
}

/**
 * Start a new persistent visitor on this browser (e.g. on logout, so the next person is counted as
 * a new visitor). Does nothing when cookies are off.
 */
export function resetVisitor(): void {
  if (!anonId) return;
  anonId = uuid();
  writeCookie(anonId, cookieOpts?.days && cookieOpts.days > 0 ? cookieOpts.days : 365);
}

/** The persistent visitor id from the cookie, or undefined when cookies are off. */
export function visitorId(): string | undefined {
  return anonId;
}

function common() {
  return { anon_id: anonId, release: opts.release, environment: opts.environment, user_id: userId, session_id: sessionId(), flags: activeFlags(), groups: Object.keys(groups).length ? { ...groups } : undefined };
}

// ---------------------------------------------------------------------------
// Feature flags
// ---------------------------------------------------------------------------

export type FlagValue = boolean | string;
let flagValues: Record<string, FlagValue> | undefined;
let flagListeners: ((flags: Record<string, FlagValue>) => void)[] = [];

function activeFlags(): Record<string, string> | undefined {
  if (!flagValues) return undefined;
  const out: Record<string, string> = {};
  for (const k of Object.keys(flagValues)) out[k] = String(flagValues[k]);
  return Object.keys(out).length ? out : undefined;
}

/** Fetch flag values for the current person (user id after identify(), else distinctId or session). */
export function loadFlags(properties?: Props): Promise<Record<string, FlagValue>> {
  if (!started || disabled || typeof fetch === 'undefined') return Promise.resolve(flagValues || {});
  const distinct = userId || opts.distinctId || anonId || sessionId() || (memFlagId = memFlagId || uuid());
  return origFetch(`${opts.endpoint}/ingest/v1/flags`, {
    method: 'POST',
    headers: { 'Content-Type': 'text/plain', 'X-Vaka-Key': opts.key },
    body: JSON.stringify({ distinct_id: distinct, user_id: userId, environment: opts.environment, properties: clean(properties) }),
  })
    .then((r) => (r.status === 200 ? r.json() : Promise.reject(new Error(`flags: HTTP ${r.status}`))))
    .then((d: { flags?: Record<string, FlagValue> }) => {
      flagValues = d.flags || {};
      for (const cb of flagListeners) cb(flagValues);
      log('flags', flagValues);
      return flagValues;
    });
}
let memFlagId: string | undefined;

/** A flag's value: `true`/`false` for boolean flags, the variant key for multivariate ones. */
export function getFlag(key: string, fallback: FlagValue = false): FlagValue {
  return flagValues && key in flagValues ? flagValues[key] : fallback;
}

/** True when a flag is on (any variant). */
export function isEnabled(key: string): boolean {
  const v = getFlag(key, false);
  return v !== false && v !== 'false';
}

/** Called with all flag values whenever they are (re)loaded. */
export function onFlags(cb: (flags: Record<string, FlagValue>) => void): void {
  flagListeners.push(cb);
  if (flagValues) cb(flagValues);
}

function clean(props?: Props): Record<string, string | number | boolean> | undefined {
  if (!props) return undefined;
  const out: Record<string, string | number | boolean> = {};
  for (const k of Object.keys(props)) {
    const v = props[k];
    if (v !== null && v !== undefined) out[k] = v;
  }
  return out;
}

/** Remove the `#fragment` from a URL unless the app uses hash routing. */
function scrubUrl(url: string): string;
function scrubUrl(url: unknown): unknown;
function scrubUrl(url: unknown): unknown {
  if (typeof url !== 'string' || opts.hashRouting) return url;
  const i = url.indexOf('#');
  return i < 0 ? url : url.slice(0, i);
}

/** Drop undefined fields, scrub the URL and run beforeSend. Returns null when the item should not be sent. */
function prepare(item: Item): Item | null {
  for (const k of Object.keys(item)) if (item[k] === undefined) delete item[k];
  if ('url' in item) item.url = scrubUrl(item.url);
  return opts.beforeSend ? opts.beforeSend(item) : item;
}

function enqueue(item: Item) {
  if (!started || disabled) return;
  const final = prepare(item);
  if (!final) return;
  queue.push(final);
  if (queue.length >= MAX_QUEUE || final.type === 'error') {
    // Errors go out quickly: the page may be about to break.
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => flush(), final.type === 'error' ? 200 : 0);
  } else {
    schedule();
  }
}

function schedule() {
  if (!timer) timer = setTimeout(() => flush(), FLUSH_MS);
}

function exceptionChain(error: unknown) {
  const out: { type: string; value: string; stacktrace: Frame[] }[] = [];
  let e: unknown = error;
  const origin = hasWindow ? location.origin : undefined;
  for (let i = 0; i < 5 && e; i++) {
    if (e instanceof Error || (typeof e === 'object' && e !== null && 'message' in e)) {
      const err = e as Error & { cause?: unknown };
      out.push({ type: err.name || 'Error', value: String(err.message || ''), stacktrace: parseStack(err.stack, origin) });
      e = err.cause;
    } else {
      out.push({ type: 'Error', value: typeof e === 'string' ? e : safeJson(e), stacktrace: [] });
      break;
    }
  }
  return out;
}

function safeJson(v: unknown): string {
  try {
    return JSON.stringify(v).slice(0, 500);
  } catch {
    return String(v);
  }
}

function installErrorHandlers() {
  window.addEventListener('error', (ev: ErrorEvent) => {
    if (!ev.error && !ev.message) return; // resource load errors
    const err = ev.error || { name: 'Error', message: ev.message, stack: ev.filename ? `at ${ev.filename}:${ev.lineno}:${ev.colno}` : '' };
    captureError(err, { handled: false, level: 'fatal' });
  });
  window.addEventListener('unhandledrejection', (ev: PromiseRejectionEvent) => {
    const reason = ev.reason;
    captureError(reason instanceof Error ? reason : { name: 'UnhandledRejection', message: safeJson(reason) }, { handled: false });
  });
}

let origFetch: typeof fetch = typeof fetch !== 'undefined' ? fetch.bind(globalThis) : (undefined as unknown as typeof fetch);

function describe(el: Element | null): string {
  if (!el || !el.tagName) return '';
  let s = el.tagName.toLowerCase();
  if (el.id) s += '#' + el.id;
  const cls = typeof el.className === 'string' ? el.className.trim().split(/\s+/).slice(0, 2).join('.') : '';
  if (cls) s += '.' + cls;
  const text = (el.textContent || '').trim().slice(0, 30);
  return text ? `${s} "${text}"` : s;
}

function installBreadcrumbs() {
  document.addEventListener(
    'click',
    (ev) => addBreadcrumb({ category: 'ui.click', message: describe(ev.target as Element) }),
    true,
  );
  for (const level of ['warn', 'error'] as const) {
    const orig = console[level];
    console[level] = function (...args: unknown[]) {
      addBreadcrumb({ category: 'console', level: level === 'warn' ? 'warning' : 'error', message: args.map((a) => (typeof a === 'string' ? a : safeJson(a))).join(' ').slice(0, 300) });
      return orig.apply(console, args);
    };
  }
  if (typeof fetch !== 'undefined') {
    const f = fetch;
    window.fetch = function (input: RequestInfo | URL, init?: RequestInit) {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : (input as Request).url;
      const method = (init && init.method) || (typeof input === 'object' && 'method' in input ? (input as Request).method : 'GET');
      const started = Date.now();
      const own = url.indexOf(opts.endpoint) === 0;
      const span = !own && trace ? startSpan({ name: `${method.toUpperCase()} ${url}`, op: 'http.client', kind: 'client' }) : undefined;
      if (span && propagate(url)) {
        const h = new Headers((init && init.headers) || (typeof input === 'object' && 'headers' in input ? (input as Request).headers : undefined));
        if (!h.has('traceparent')) h.set('traceparent', `00-${span.traceId}-${span.spanId}-01`);
        init = { ...(init || {}), headers: h };
      }
      return f.call(window, input, init).then(
        (r) => {
          span?.end(r.status >= 500 ? 'error' : 'ok', { method: method.toUpperCase(), status_code: r.status });
          if (!own)
            addBreadcrumb({
              category: 'http',
              level: r.status >= 400 ? 'warning' : 'info',
              message: `${method} ${url} ${r.status}`,
              data: { method, url, status_code: r.status, duration_ms: Date.now() - started },
            });
          return r;
        },
        (e: unknown) => {
          span?.end('error', { method: method.toUpperCase() });
          if (!own) addBreadcrumb({ category: 'http', level: 'error', message: `${method} ${url} failed`, data: { method, url, duration_ms: Date.now() - started } });
          throw e;
        },
      );
    };
  }
}

let stopAutocapture: (() => void) | undefined;

function startAutocapture() {
  stopAutocapture = installAutocapture(typeof opts.autocapture === 'object' ? opts.autocapture : {}, (name, props) => {
    track(name, props);
    if (name === '$rage_click' || name === '$dead_click') addBreadcrumb({ category: 'ui.frustration', level: 'warning', message: `${name.slice(1)} ${props.selector}` });
  });
}

function installPageviews() {
  const onNav = () => {
    const href = opts.hashRouting ? location.href : location.href.split('#')[0];
    const last = opts.hashRouting ? lastUrl : lastUrl.split('#')[0];
    if (href === last) return;
    addBreadcrumb({ category: 'navigation', message: `${lastUrl ? new URL(lastUrl).pathname : ''} -> ${location.pathname}` });
    pageview(href);
  };
  for (const m of ['pushState', 'replaceState'] as const) {
    const orig = history[m];
    history[m] = function (this: History, ...args: Parameters<History['pushState']>) {
      const r = orig.apply(this, args);
      setTimeout(onNav, 0);
      return r;
    } as History['pushState'];
  }
  window.addEventListener('popstate', onNav);
  if (opts.hashRouting) window.addEventListener('hashchange', onNav);
  if ((document as Document & { prerendering?: boolean }).prerendering) {
    // Speculative prerender (Speculation Rules): count the view only if the user opens the page.
    document.addEventListener('prerenderingchange', onNav, { once: true });
  } else if ((document.visibilityState as string) === 'prerender') {
    document.addEventListener('visibilitychange', onNav, { once: true });
  } else {
    onNav();
  }
}

// ---------------------------------------------------------------------------
// Tracing
// ---------------------------------------------------------------------------

export interface Span {
  traceId: string;
  spanId: string;
  setAttribute(key: string, value: string | number | boolean): void;
  setMeasurement(key: string, value: number): void;
  /** Finish the span and send it. */
  end(status?: 'ok' | 'error' | 'cancelled', http?: { method?: string; status_code?: number }): void;
}

export interface SpanOptions {
  name: string;
  /** Kind of work, e.g. `function`, `ui.render`, `http.client` (default `function`). */
  op?: string;
  kind?: string;
  /** Start a new trace instead of nesting under the current one. */
  root?: boolean;
  attributes?: Record<string, string | number | boolean>;
}

let trace: { id: string; rootSpanId: string; transaction: string } | undefined;

function hex(bytes: number): string {
  let out = '';
  const c = hasWindow ? window.crypto : undefined;
  if (c && c.getRandomValues) {
    const a = new Uint8Array(bytes);
    c.getRandomValues(a);
    a.forEach((b) => (out += b.toString(16).padStart(2, '0')));
    return out;
  }
  for (let i = 0; i < bytes * 2; i++) out += ((Math.random() * 16) | 0).toString(16);
  return out;
}

/** The current trace id, if this page load is traced. */
export function traceId(): string | undefined {
  return trace?.id;
}

/**
 * Time an operation. Child of the current page load's trace unless `root` is set or the page is
 * not traced (then it starts its own trace).
 */
export function startSpan(o: SpanOptions): Span {
  const start = Date.now();
  const nested = !o.root && trace;
  const tid = nested ? trace!.id : hex(16);
  const sid = hex(8);
  const attributes: Record<string, string | number | boolean> = { ...(o.attributes || {}) };
  const measurements: Record<string, number> = {};
  let done = false;
  return {
    traceId: tid,
    spanId: sid,
    setAttribute: (k, v) => {
      attributes[k] = v;
    },
    setMeasurement: (k, v) => {
      measurements[k] = v;
    },
    end: (status = 'ok', http) => {
      if (done || !started) return;
      done = true;
      sendSpan({
        trace_id: tid,
        span_id: sid,
        parent_span_id: nested ? trace!.rootSpanId : undefined,
        name: o.name,
        op: o.op || 'function',
        kind: o.kind,
        status,
        transaction: nested ? trace!.transaction : undefined,
        start_timestamp: start,
        timestamp: Date.now(),
        http,
        attributes: Object.keys(attributes).length ? attributes : undefined,
        measurements: Object.keys(measurements).length ? measurements : undefined,
      });
    },
  };
}

function sendSpan(span: Record<string, unknown>) {
  enqueue({ type: 'span', platform: 'javascript', ...span, ...common() } as Item);
}

function propagate(url: string): boolean {
  const targets = opts.tracePropagationTargets;
  if (!targets) {
    if (!hasWindow) return false;
    return url.indexOf('/') === 0 || url.indexOf(location.origin) === 0;
  }
  return targets.some((t) => (typeof t === 'string' ? url.indexOf(t) === 0 : t.test(url)));
}

type ResourceEntry = { name: string; initiatorType: string; startTime: number; responseEnd: number; duration: number; renderBlockingStatus?: string; encodedBodySize?: number };

/** Render-blocking resources (Chromium's renderBlockingStatus) as span fields; URLs lose their query string. */
export function _blockingResources(entries: ResourceEntry[]) {
  return entries
    .filter((r) => r.renderBlockingStatus === 'blocking' && r.duration >= 50)
    .sort((a, b) => b.duration - a.duration)
    .slice(0, 10)
    .map((r) => {
      const url = r.name.split(/[?#]/)[0];
      const css = r.initiatorType === 'css' || /\.css$/i.test(url) || (r.initiatorType === 'link' && !/\.m?js$/i.test(url));
      const attributes: Record<string, unknown> = { 'resource.render_blocking_status': 'blocking' };
      if (r.encodedBodySize) attributes['http.response_content_length'] = r.encodedBodySize;
      return { name: url, op: css ? 'resource.css' : 'resource.script', start: r.startTime, end: r.responseEnd, attributes };
    });
}

function installTracing() {
  const path = location.pathname;
  trace = { id: hex(16), rootSpanId: hex(8), transaction: path };
  const t = trace;
  const perf = window.performance;
  const origin = perf && perf.timeOrigin ? perf.timeOrigin : Date.now();
  const vitals: Record<string, number> = {};
  const sendPageload = () => {
    const nav = perf && perf.getEntriesByType ? (perf.getEntriesByType('navigation')[0] as PerformanceNavigationTiming | undefined) : undefined;
    const end = nav && nav.loadEventEnd > 0 ? nav.loadEventEnd : perf ? perf.now() : 0;
    const m: Record<string, number> = {};
    if (nav) {
      m.ttfb = Math.max(0, nav.responseStart);
      m.dom_content_loaded = nav.domContentLoadedEventEnd;
      m.load = nav.loadEventEnd;
      if (nav.responseStart > 0) vitals.ttfb = Math.max(0, nav.responseStart);
    }
    if (vitals.fcp) m.fcp = vitals.fcp;
    sendSpan({ trace_id: t.id, span_id: t.rootSpanId, name: path, op: 'pageload', transaction: path, start_timestamp: Math.round(origin), timestamp: Math.round(origin + end), measurements: m });
    // Render-blocking scripts and stylesheets, so Vaka can flag the ones that delay first paint.
    const resources = perf && perf.getEntriesByType ? (perf.getEntriesByType('resource') as unknown as ResourceEntry[]) : [];
    for (const { start, end: done, ...r } of _blockingResources(resources)) {
      sendSpan({ trace_id: t.id, span_id: hex(8), parent_span_id: t.rootSpanId, transaction: path, ...r, start_timestamp: Math.round(origin + start), timestamp: Math.round(origin + done) });
    }
  };
  if (document.readyState === 'complete') setTimeout(sendPageload, 0);
  else window.addEventListener('load', () => setTimeout(sendPageload, 0), { once: true });
  const observe = (type: string, cb: (entries: PerformanceEntry[]) => void, extra?: Record<string, unknown>) => {
    try {
      if (typeof PerformanceObserver === 'undefined' || !(PerformanceObserver.supportedEntryTypes || []).includes(type)) return;
      new PerformanceObserver((list) => cb(list.getEntries())).observe({ type, buffered: true, ...(extra || {}) } as PerformanceObserverInit);
    } catch {
      /* unsupported */
    }
  };
  observe('paint', (es) => es.forEach((e) => e.name === 'first-contentful-paint' && (vitals.fcp = e.startTime)));
  observe('largest-contentful-paint', (es) => es.length && (vitals.lcp = es[es.length - 1].startTime));
  let cls = 0;
  observe('layout-shift', (es) =>
    es.forEach((e) => {
      const ls = e as PerformanceEntry & { value: number; hadRecentInput: boolean };
      if (!ls.hadRecentInput) vitals.cls = cls += ls.value;
    }),
  );
  observe('event', (es) => es.forEach((e) => (e as PerformanceEntry & { interactionId?: number }).interactionId && (vitals.inp = Math.max(vitals.inp || 0, e.duration))), { durationThreshold: 40 });
  let sent = false;
  const sendVitals = () => {
    if (sent || !Object.keys(vitals).length) return;
    sent = true;
    const now = Date.now();
    sendSpan({ trace_id: t.id, span_id: hex(8), parent_span_id: t.rootSpanId, name: path, op: 'web.vitals', transaction: path, start_timestamp: Math.round(origin), timestamp: now, measurements: { ...vitals } });
  };
  document.addEventListener('visibilitychange', () => document.visibilityState === 'hidden' && sendVitals());
  window.addEventListener('pagehide', sendVitals);
}

// ---------------------------------------------------------------------------
// Custom metrics
// ---------------------------------------------------------------------------

function record(kind: 'counter' | 'gauge' | 'distribution' | 'set', name: string, value: number | string, o?: MetricOptions): void {
  if (!started || disabled || !aggregator) return;
  aggregator.add(kind, name, value, o, traceId());
}

function flushMetrics(): void {
  if (!started || disabled || !aggregator || !aggregator.size) return;
  for (const item of aggregator.drain({ release: opts.release, environment: opts.environment })) enqueue(item as Item);
}

const perfNow = () => (typeof performance !== 'undefined' && performance.now ? performance.now() : Date.now());

/**
 * Custom metrics, aggregated in memory and sent every 10 s, on flush() and when the page is hidden:
 * `metrics.count('checkout.completed', 1, { tags: { region: 'eu' } })`,
 * `metrics.gauge('cart.items', 3)`, `metrics.distribution('search.latency', 120, { unit: 'millisecond' })`,
 * `metrics.set('active.accounts', accountId)`. See docs/metrics.md.
 */
export const metrics = {
  /** Add `value` (default 1) to a counter. */
  count(name: string, value = 1, o?: MetricOptions): void {
    record('counter', name, value, o);
  },
  /** Record the current value of something (items in cart, open dialogs, memory). */
  gauge(name: string, value: number, o?: MetricOptions): void {
    record('gauge', name, value, o);
  },
  /** Record one sample of a distribution (latency, size); percentiles are computed server-side. */
  distribution(name: string, value: number, o?: MetricOptions): void {
    record('distribution', name, value, o);
  },
  /** Count unique members (account ids, tenants). Members are hashed by Vaka, never stored. */
  set(name: string, value: string | number, o?: MetricOptions): void {
    record('set', name, value, o);
  },
  /** Run `fn` and record its duration in milliseconds as a distribution (also when it throws). */
  async timing<T>(name: string, fn: () => T | Promise<T>, o?: Omit<MetricOptions, 'unit'>): Promise<T> {
    const t0 = perfNow();
    try {
      return await fn();
    } finally {
      record('distribution', name, perfNow() - t0, { ...o, unit: 'millisecond' });
    }
  },
};

/** Whether init() ran and the SDK is sending (false on ignored localhost or a rejected key). */
type Hook<T> = ((v: T) => void)[];
const hooks = { crumb: [] as Hook<Breadcrumb>, error: [] as Hook<{ eventId: string; error: unknown; handled: boolean }> };

function notify<T>(list: Hook<T>, v: T) {
  for (const cb of list) {
    try {
      cb(v);
    } catch {
      /* listener failed */
    }
  }
}

/**
 * For Vaka's optional modules (session replay): the settings they need and what the core records.
 * Not a public API.
 */
export const _internal = {
  scrubUrl: (url: string): string => (started ? scrubUrl(url) : url),
  config: () =>
    started && !disabled
      ? { key: opts.key, endpoint: opts.endpoint, release: opts.release, environment: opts.environment, userId, anonId, debug: !!opts.debug, automation }
      : undefined,
  onBreadcrumb(cb: (b: Breadcrumb) => void): () => void {
    hooks.crumb.push(cb);
    return () => void (hooks.crumb = hooks.crumb.filter((x) => x !== cb));
  },
  onError(cb: (e: { eventId: string; error: unknown; handled: boolean }) => void): () => void {
    hooks.error.push(cb);
    return () => void (hooks.error = hooks.error.filter((x) => x !== cb));
  },
};

export function isActive(): boolean {
  return started && !disabled;
}

/** For tests: reset all state. */
export function _reset(): void {
  started = false;
  disabled = false;
  queue = [];
  crumbs = [];
  memSession = undefined;
  anonId = undefined;
  cookieOpts = undefined;
  trace = undefined;
  flagValues = undefined;
  flagListeners = [];
  memFlagId = undefined;
  userId = undefined;
  groups = {};
  tags = {};
  lastUrl = '';
  lastEvent = undefined;
  unhandledListeners = [];
  backoffUntil = 0;
  automation = '';
  if (stopAutocapture) stopAutocapture();
  stopAutocapture = undefined;
  if (engagement) engagement.stop();
  engagement = undefined;
  if (metricsTimer) clearInterval(metricsTimer);
  metricsTimer = undefined;
  aggregator = undefined;
  if (timer) clearTimeout(timer);
  timer = undefined;
  origFetch = typeof fetch !== 'undefined' ? fetch.bind(globalThis) : origFetch;
}

export { parseStack };
