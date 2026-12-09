import { test } from 'node:test';
import assert from 'node:assert/strict';
import { buildSync } from 'esbuild';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

// Bundle the modules on their own: the SDK entry reads `window` at load time, so the browser
// globals below must exist before it is imported.
const dir = mkdtempSync(join(tmpdir(), 'vaka-eng-'));
const bundle = (name) => {
  const out = join(dir, `${name}.mjs`);
  buildSync({ entryPoints: [new URL(`../src/${name}.ts`, import.meta.url).pathname], bundle: true, format: 'esm', outfile: out, logLevel: 'silent' });
  return out;
};

class Target {
  constructor() {
    this.listeners = {};
  }
  addEventListener(t, f) {
    (this.listeners[t] ||= []).push(f);
  }
  removeEventListener(t, f) {
    this.listeners[t] = (this.listeners[t] || []).filter((g) => g !== f);
  }
  dispatch(t) {
    for (const f of [...(this.listeners[t] || [])]) f({ type: t });
  }
}

const { installEngagement, MAX_ENGAGED_MS } = await import(bundle('engagement'));

function fakePage() {
  let t = 1000;
  const win = new Target();
  const doc = Object.assign(new Target(), { visibilityState: 'visible', focused: true });
  doc.hasFocus = () => doc.focused;
  const hide = () => {
    doc.visibilityState = 'hidden';
    doc.dispatch('visibilitychange');
  };
  const show = () => {
    doc.visibilityState = 'visible';
    doc.dispatch('visibilitychange');
  };
  return { win, doc, hide, show, clock: () => t, tick: (ms) => (t += ms) };
}

test('counts time while the page is visible and focused', () => {
  const p = fakePage();
  const e = installEngagement(p.win, p.doc, p.clock);
  p.tick(4000);
  assert.equal(e.take(), 4000);
  // take() resets the count and keeps counting.
  p.tick(1500);
  assert.equal(e.take(), 1500);
  assert.equal(e.take(), 0);
  e.stop();
});

test('hidden and blurred time does not count', () => {
  const p = fakePage();
  const e = installEngagement(p.win, p.doc, p.clock);
  p.tick(2000);
  p.hide();
  p.tick(60000);
  p.show();
  p.tick(1000);
  p.doc.focused = false;
  p.win.dispatch('blur');
  p.tick(30000);
  p.doc.focused = true;
  p.win.dispatch('focus');
  p.tick(500);
  assert.equal(e.take(), 3500);
  e.stop();
});

test('a page opened in the background starts counting when shown', () => {
  const p = fakePage();
  p.doc.visibilityState = 'hidden';
  const e = installEngagement(p.win, p.doc, p.clock);
  p.tick(10000);
  assert.equal(e.take(), 0);
  p.show();
  p.tick(700);
  assert.equal(e.take(), 700);
  e.stop();
});

test('one report is capped and stop() removes the listeners', () => {
  const p = fakePage();
  const e = installEngagement(p.win, p.doc, p.clock);
  p.tick(MAX_ENGAGED_MS * 3);
  assert.equal(e.take(), MAX_ENGAGED_MS);
  e.stop();
  assert.equal((p.doc.listeners.visibilitychange || []).length, 0);
  assert.equal((p.win.listeners.focus || []).length, 0);
  assert.equal((p.win.listeners.blur || []).length, 0);
});

test('the SDK sends $engagement for the page left on navigation and when hidden', async () => {
  const p = fakePage();
  const realNow = Date.now;
  let clock = 1_700_000_000_000;
  Date.now = () => clock;
  const store = {};
  globalThis.window = Object.assign(p.win, {
    crypto: globalThis.crypto,
    sessionStorage: { getItem: (k) => store[k] ?? null, setItem: (k, v) => (store[k] = v) },
  });
  globalThis.document = Object.assign(p.doc, { referrer: 'https://www.google.com/', currentScript: null });
  globalThis.location = { href: 'https://site.example/', hostname: 'site.example', pathname: '/' };
  globalThis.history = { pushState() {}, replaceState() {} };
  const beacons = [];
  const posts = [];
  Object.defineProperty(globalThis, 'navigator', {
    value: { sendBeacon: (url, blob) => (beacons.push(blob), true), userAgent: 'test' },
    configurable: true,
  });
  globalThis.fetch = async (_url, req) => {
    posts.push(JSON.parse(req.body));
    return { status: 202 };
  };
  try {
    const Vaka = await import(bundle('index'));
    Vaka.init({ key: 'vk_test', endpoint: 'https://vaka.example.com', autocapture: false, breadcrumbs: false, captureErrors: false });
    clock += 5000;
    // SPA navigation: the engagement on "/" goes out before the new pageview.
    globalThis.location.href = 'https://site.example/pricing';
    globalThis.location.pathname = '/pricing';
    Vaka.pageview();
    clock += 2000;
    p.hide();
    assert.equal(beacons.length, 1);
    const items = JSON.parse(await beacons[0].text()).items;
    assert.deepEqual(
      items.map((i) => [i.name, i.url, i.props && i.props.engaged_ms]),
      [
        ['pageview', 'https://site.example/', undefined],
        ['$engagement', 'https://site.example/', 5000],
        ['pageview', 'https://site.example/pricing', undefined],
        ['$engagement', 'https://site.example/pricing', 2000],
      ],
    );
    const sid = items[0].session_id;
    assert.ok(sid);
    assert.ok(items.every((i) => i.session_id === sid));
    // Hidden time is not reported again; nothing is sent for zero engagement.
    clock += 60000;
    p.hide();
    assert.equal(beacons.length, 1);

    // engagement: false turns it off.
    Vaka._reset();
    beacons.length = 0;
    p.show();
    Vaka.init({ key: 'vk_test', endpoint: 'https://vaka.example.com', engagement: false, autocapture: false, breadcrumbs: false, captureErrors: false });
    clock += 5000;
    p.hide();
    const names = beacons.length ? JSON.parse(await beacons[0].text()).items.map((i) => i.name) : [];
    assert.ok(!names.includes('$engagement'), names.join());
  } finally {
    Date.now = realNow;
    delete globalThis.window;
    delete globalThis.document;
    delete globalThis.location;
    delete globalThis.history;
  }
});
