/**
 * Engagement time: how long the page was visible and focused (GA4's "user engagement").
 * The SDK reads it with `take()` when the page is hidden or the SPA navigates, and sends it as
 * a `$engagement` event for the page being left. Vaka uses it for time on page, session
 * duration and engaged sessions.
 */

export interface Engagement {
  /** Engaged milliseconds since the last call (or since install), then start counting again. */
  take(): number;
  stop(): void;
}

/** One report never claims more than this (a tab left open and focused overnight). */
export const MAX_ENGAGED_MS = 30 * 60 * 1000;

interface Win {
  addEventListener(t: string, f: () => void): void;
  removeEventListener(t: string, f: () => void): void;
}
interface Doc extends Win {
  visibilityState: string;
  hasFocus?: () => boolean;
}

export function installEngagement(win: Win, doc: Doc, clock: () => number = () => Date.now()): Engagement {
  let total = 0;
  let since: number | undefined;
  const active = () => doc.visibilityState === 'visible' && (typeof doc.hasFocus !== 'function' || doc.hasFocus());
  const pause = () => {
    if (since === undefined) return;
    total += Math.max(0, clock() - since);
    since = undefined;
  };
  const resume = () => {
    if (since === undefined && active()) since = clock();
  };
  const onVisibility = () => (doc.visibilityState === 'visible' ? resume() : pause());
  const onFocus = () => resume();
  const onBlur = () => pause();
  doc.addEventListener('visibilitychange', onVisibility);
  win.addEventListener('focus', onFocus);
  win.addEventListener('blur', onBlur);
  resume();
  return {
    take() {
      pause();
      const t = Math.min(MAX_ENGAGED_MS, Math.round(total));
      total = 0;
      resume();
      return t;
    },
    stop() {
      doc.removeEventListener('visibilitychange', onVisibility);
      win.removeEventListener('focus', onFocus);
      win.removeEventListener('blur', onBlur);
    },
  };
}
