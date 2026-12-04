/**
 * Web autocapture: frustration signals (rage and dead clicks) and intent signals (outbound links,
 * file downloads, form submits), sent as `$rage_click`, `$dead_click`, `$outbound`, `$download`
 * and `$form_submit` events with the element's CSS selector. The text of inputs, textareas and
 * selects is never read; form submits carry the form's shape (selector, method, action path,
 * field count), not its values.
 */

export interface AutocaptureOptions {
  /** Three or more clicks within a second on the same spot (default true). */
  rageClicks?: boolean;
  /** A click on a link or button after which nothing happens: no DOM change, navigation or scroll (default true). */
  deadClicks?: boolean;
  /** Clicks on links to another host (default true). */
  outboundLinks?: boolean;
  /** Clicks on links with a `download` attribute or a file extension (default true). */
  downloads?: boolean;
  /** Form submissions, without field values (default true). */
  formSubmits?: boolean;
  /**
   * Send the visible text (or aria-label) of the clicked link or button, at most 40 characters
   * (default true). Text of form fields is never sent. Mark an element with `data-vaka-mask` to
   * send no text for it and its children.
   */
  elementText?: boolean;
  /** Wait this long for a reaction before calling a click dead (default 2500 ms). */
  deadClickTimeoutMs?: number;
}

type Emit = (name: string, props: Record<string, string | number | boolean>) => void;

const RAGE_CLICKS = 3;
const RAGE_WINDOW_MS = 1000;
const RAGE_RADIUS_PX = 30;
const DOWNLOAD_EXT = /\.(pdf|zip|gz|tgz|bz2|xz|7z|rar|tar|dmg|pkg|exe|msi|apk|aab|ipa|deb|rpm|appimage|iso|csv|tsv|xlsx?|docx?|pptx?|odt|ods|key|numbers|pages|epub|mp3|wav|flac|mp4|mov|avi|mkv|webm|json|xml|txt|md|rtf|svg|psd|ai|sketch|fig)$/i;
const INTERACTIVE = 'a[href],button,[role="button"],[role="link"],[role="menuitem"],[role="tab"],input[type="submit"],input[type="button"],input[type="reset"],summary';
const NO_CAPTURE = '[data-vaka-no-capture]';

/** A short CSS selector for an element: `[data-vaka-name]`, `#id`, or up to three tag.class levels. */
export function selectorFor(el: Element | null): string {
  if (!el || !el.tagName) return '';
  const parts: string[] = [];
  let cur: Element | null = el;
  for (let depth = 0; cur && cur.tagName && depth < 3; depth++) {
    const name = cur.getAttribute && cur.getAttribute('data-vaka-name');
    if (name) {
      parts.unshift(`[data-vaka-name="${name.slice(0, 60)}"]`);
      break;
    }
    let s = cur.tagName.toLowerCase();
    if (s === 'html' || s === 'body') break;
    if (cur.id && /^[A-Za-z][\w-]{0,59}$/.test(cur.id) && !/\d{3,}/.test(cur.id)) {
      parts.unshift(`${s}#${cur.id}`);
      break;
    }
    const cls = typeof cur.className === 'string' ? cur.className.trim().split(/\s+/).filter(stableClass).slice(0, 2) : [];
    if (cls.length) s += '.' + cls.join('.');
    parts.unshift(s);
    cur = cur.parentElement;
  }
  return parts.join(' > ').slice(0, 200);
}

// Generated class names (CSS modules, styled-components, emotion, hashes) change between builds.
function stableClass(c: string): boolean {
  return !!c && c.length <= 40 && !/\d{3,}|^(css|sc|jsx|emotion)-|__[A-Za-z0-9]{5,}$|^[a-z]{1,3}[A-Z0-9][A-Za-z0-9]{4,}$/.test(c) && !/[:[\]/]/.test(c);
}

function textOf(el: Element): string {
  if (el.closest && el.closest('[data-vaka-mask]')) return '';
  const tag = el.tagName.toLowerCase();
  if (tag === 'textarea' || tag === 'select') return '';
  if (tag === 'input') {
    const t = ((el as HTMLInputElement).type || '').toLowerCase();
    return t === 'submit' || t === 'button' || t === 'reset' ? ((el as HTMLInputElement).value || '').trim().slice(0, 40) : '';
  }
  if (el.querySelector && el.querySelector('input,textarea,select,[contenteditable]')) return '';
  const label = el.getAttribute('aria-label') || el.textContent || '';
  return label.replace(/\s+/g, ' ').trim().slice(0, 40);
}

/** Origin + path of a URL, without query or fragment (they often carry tokens). */
function bare(u: URL): string {
  return u.origin + u.pathname;
}

export function installAutocapture(o: AutocaptureOptions, emit: Emit): () => void {
  const doc = document;
  const win = window;
  const cfg = { rageClicks: true, deadClicks: true, outboundLinks: true, downloads: true, formSubmits: true, elementText: true, deadClickTimeoutMs: 2500, ...o };
  const elementProps = (el: Element): Record<string, string> => {
    const p: Record<string, string> = { selector: selectorFor(el), tag: el.tagName.toLowerCase() };
    const text = cfg.elementText ? textOf(el) : '';
    if (text) p.text = text;
    return p;
  };

  let recent: { t: number; x: number; y: number }[] = [];
  let rageReported = 0;
  let lastMutation = 0;
  let lastScroll = 0;
  let lastNav = 0;
  // One pending dead-click check per element, so a burst of clicks reports once.
  const pendingDead = new Set<Element>();
  const cleanups: (() => void)[] = [];
  const on = (target: EventTarget, type: string, fn: (ev: Event) => void) => {
    target.addEventListener(type, fn, true);
    cleanups.push(() => target.removeEventListener(type, fn, true));
  };

  if (cfg.deadClicks && typeof MutationObserver !== 'undefined') {
    const mo = new MutationObserver(() => (lastMutation = Date.now()));
    mo.observe(doc.documentElement || doc, { childList: true, subtree: true, attributes: true, characterData: true });
    cleanups.push(() => mo.disconnect());
    on(win, 'scroll', () => (lastScroll = Date.now()));
    on(doc, 'scroll', () => (lastScroll = Date.now()));
    for (const t of ['popstate', 'hashchange', 'pagehide', 'beforeunload']) on(win, t, () => (lastNav = Date.now()));
  }

  on(doc, 'click', (ev) => {
    const e = ev as MouseEvent;
    const target = e.target as Element | null;
    if (!target || !target.tagName || (target.closest && target.closest(NO_CAPTURE))) return;
    const t = Date.now();

    if (cfg.rageClicks) {
      recent = recent.filter((c) => t - c.t <= RAGE_WINDOW_MS && Math.abs(c.x - e.clientX) <= RAGE_RADIUS_PX && Math.abs(c.y - e.clientY) <= RAGE_RADIUS_PX);
      recent.push({ t, x: e.clientX, y: e.clientY });
      // One event per burst: report at the third click, then not again until the burst ends.
      if (recent.length >= RAGE_CLICKS && t - rageReported > RAGE_WINDOW_MS) {
        rageReported = t;
        emit('$rage_click', { ...elementProps(target), clicks: recent.length });
      } else if (recent.length >= RAGE_CLICKS) {
        rageReported = t;
      }
    }

    const el = target.closest ? target.closest(INTERACTIVE) : null;
    if (!el) return;
    const link = el.tagName.toLowerCase() === 'a' ? (el as HTMLAnchorElement) : null;
    let leavesPage = false;
    if (link && link.href) {
      let u: URL | undefined;
      try {
        u = new URL(link.href, location.href);
      } catch {
        /* bad href */
      }
      if (u && (u.protocol === 'http:' || u.protocol === 'https:')) {
        const file = link.hasAttribute('download') || DOWNLOAD_EXT.test(u.pathname);
        if (file) {
          leavesPage = true;
          if (cfg.downloads) {
            const name = link.getAttribute('download') || decodeURIComponent(u.pathname.split('/').pop() || '');
            const ext = (name.match(/\.([A-Za-z0-9]{1,10})$/) || [])[1];
            emit('$download', { ...elementProps(el), href: bare(u), file: name.slice(0, 200), ...(ext ? { extension: ext.toLowerCase() } : {}) });
          }
        } else if (u.host !== location.host) {
          leavesPage = true;
          if (cfg.outboundLinks) emit('$outbound', { ...elementProps(el), href: bare(u), host: u.host });
        }
      } else if (u) {
        leavesPage = true; // mailto:, tel:, custom schemes open something else
      }
      if (link.target && link.target !== '_self') leavesPage = true;
    }

    if (cfg.deadClicks && !leavesPage && !pendingDead.has(el)) {
      const tag = el.tagName.toLowerCase();
      const type = ((el as HTMLInputElement).type || '').toLowerCase();
      // Submit buttons are judged by their form's submit event; disabled controls are expected to do nothing.
      if ((el as HTMLButtonElement).disabled || el.getAttribute('aria-disabled') === 'true') return;
      if ((tag === 'button' && (type === '' || type === 'submit') && (el as HTMLButtonElement).form) || (tag === 'input' && type === 'submit')) return;
      if (el.closest('[contenteditable]')) return;
      const startUrl = location.href;
      pendingDead.add(el);
      setTimeout(() => {
        pendingDead.delete(el);
        if (lastMutation >= t || lastScroll >= t || lastNav >= t || location.href !== startUrl) return;
        if (doc.visibilityState === 'hidden') return;
        emit('$dead_click', { ...elementProps(el), timeout_ms: cfg.deadClickTimeoutMs });
      }, cfg.deadClickTimeoutMs);
    }
  });

  if (cfg.formSubmits) {
    on(doc, 'submit', (ev) => {
      const form = ev.target as HTMLFormElement | null;
      if (!form || !form.tagName || (form.closest && form.closest(NO_CAPTURE))) return;
      const props: Record<string, string | number | boolean> = { selector: selectorFor(form), tag: 'form', method: (form.getAttribute('method') || 'get').toLowerCase() };
      const id = form.getAttribute('name') || form.id;
      if (id) props.form = id.slice(0, 100);
      const action = form.getAttribute('action');
      if (action) {
        try {
          props.action = new URL(action, location.href).pathname.slice(0, 200);
        } catch {
          /* bad action */
        }
      }
      if (form.elements) props.fields = Array.prototype.filter.call(form.elements, (f: Element) => /^(input|select|textarea)$/i.test(f.tagName) && (f as HTMLInputElement).type !== 'hidden').length;
      emit('$form_submit', props);
    });
  }

  return () => cleanups.forEach((c) => c());
}
