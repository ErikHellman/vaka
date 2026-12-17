import { test } from 'node:test';
import assert from 'node:assert/strict';

// Minimal browser globals with a cookie jar, set before the SDK module loads.
const jar = new Map();
const writes = [];
globalThis.window = globalThis;
globalThis.location = { href: 'https://shop.example.com/', hostname: 'shop.example.com', protocol: 'https:' };
globalThis.document = {
  referrer: '',
  visibilityState: 'visible',
  addEventListener() {},
  removeEventListener() {},
  get cookie() {
    return [...jar].map(([k, v]) => `${k}=${v}`).join('; ');
  },
  set cookie(c) {
    writes.push(c);
    const [kv, ...attrs] = c.split(';').map((s) => s.trim());
    const [k, v] = kv.split('=');
    if (attrs.includes('Max-Age=0')) jar.delete(k);
    else jar.set(k, v);
  },
};
globalThis.addEventListener = () => {};
globalThis.history = { pushState() {}, replaceState() {} };

const Vaka = await import('../dist/vaka.mjs');

function capture() {
  const bodies = [];
  globalThis.fetch = async (_url, req) => {
    bodies.push(JSON.parse(req.body));
    return { status: 202, json: async () => ({}) };
  };
  return () => bodies.flatMap((b) => b.items || []);
}

const base = { key: 'vk_test', endpoint: 'https://vaka.example.com', autoPageviews: false, captureErrors: false, breadcrumbs: false, autocapture: false, engagement: false };

test('cookieless by default: no cookie, no anon_id', async () => {
  jar.clear();
  writes.length = 0;
  const items = capture();
  Vaka._reset();
  Vaka.init(base);
  Vaka.track('a');
  await Vaka.flush();
  assert.equal(writes.length, 0);
  assert.equal(items()[0].anon_id, undefined);
  assert.equal(Vaka.visitorId(), undefined);
});

test('cookie option stores a long-lived visitor id and sends it as anon_id', async () => {
  jar.clear();
  writes.length = 0;
  const items = capture();
  Vaka._reset();
  Vaka.init({ ...base, cookie: { domain: '.example.com', days: 400 } });
  const vid = Vaka.visitorId();
  assert.match(vid, /^[0-9a-f-]{36}$/);
  assert.equal(jar.get('vaka_vid'), vid);
  assert.match(writes[0], /Max-Age=34560000/);
  assert.match(writes[0], /Domain=\.example\.com/);
  assert.match(writes[0], /SameSite=Lax/);
  assert.match(writes[0], /Secure/);
  Vaka.track('a');
  Vaka.identify('u_1');
  await Vaka.flush();
  const it = items();
  assert.equal(it[0].anon_id, vid);
  assert.equal(it.find((i) => i.type === 'identify').anon_id, vid);

  // A later page load (new SDK instance) reuses the cookie and renews it.
  Vaka._reset();
  Vaka.init({ ...base, cookie: true });
  assert.equal(Vaka.visitorId(), vid);
  assert.equal(writes.length, 2);
});

test('enableCookies after consent, resetVisitor and disableCookies', async () => {
  jar.clear();
  Vaka._reset();
  Vaka.init(base);
  assert.equal(Vaka.visitorId(), undefined);
  const vid = Vaka.enableCookies();
  assert.equal(jar.get('vaka_vid'), vid);
  Vaka.resetVisitor();
  assert.notEqual(Vaka.visitorId(), vid);
  assert.equal(jar.get('vaka_vid'), Vaka.visitorId());
  Vaka.disableCookies();
  assert.equal(Vaka.visitorId(), undefined);
  assert.equal(jar.has('vaka_vid'), false);
});

test('a tampered cookie value is replaced', () => {
  jar.clear();
  jar.set('vaka_vid', '<script>');
  Vaka._reset();
  Vaka.init({ ...base, cookie: true });
  assert.match(Vaka.visitorId(), /^[0-9a-f-]{36}$/);
});
