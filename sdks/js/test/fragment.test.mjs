import { test } from 'node:test';
import assert from 'node:assert/strict';

// Browser globals with a secret in the URL fragment, set before the SDK module loads.
const SECRET = 'key=s3cr3t&host=h0st';
globalThis.window = globalThis;
globalThis.location = { href: `https://meet.example.com/room/42?x=1#${SECRET}`, hostname: 'meet.example.com', protocol: 'https:', pathname: '/room/42', origin: 'https://meet.example.com' };
globalThis.document = { referrer: '', visibilityState: 'visible', cookie: '', addEventListener() {}, removeEventListener() {} };
globalThis.addEventListener = () => {};
globalThis.history = { pushState() {}, replaceState() {} };

const Vaka = await import('../dist/vaka.mjs');

function capture() {
  const sent = [];
  globalThis.fetch = async (url, req) => {
    sent.push({ url, body: req.body });
    if (url.endsWith('/ingest/v1/feedback')) return { status: 202, json: async () => ({ id: 'f1', short_id: 'W-F1' }) };
    return { status: 202, json: async () => ({}) };
  };
  return sent;
}

const base = { key: 'vk_test', endpoint: 'https://vaka.example.com', autoPageviews: false, captureErrors: false, breadcrumbs: false, autocapture: false, engagement: false };

async function sendAll() {
  Vaka.pageview();
  Vaka.track('joined');
  Vaka.captureError(new Error('boom'));
  Vaka.captureMessage('hello');
  await Vaka.captureFeedback({ message: 'audio is choppy' });
  await Vaka.flush();
}

test('no #fragment leaves the browser by default, for any item type', async () => {
  const sent = capture();
  Vaka._reset();
  Vaka.init(base);
  await sendAll();
  const raw = sent.map((s) => String(s.body)).join('\n');
  assert.ok(!raw.includes(SECRET), raw);
  assert.ok(!raw.includes('#'), raw);
  const fb = JSON.parse(sent.find((s) => s.url.endsWith('/ingest/v1/feedback')).body);
  assert.equal(fb.url, 'https://meet.example.com/room/42?x=1');
  const items = sent.filter((s) => s.url.endsWith('/ingest/v1/batch')).flatMap((s) => JSON.parse(s.body).items);
  assert.equal(items.length, 4);
  for (const it of items) assert.equal(it.url, 'https://meet.example.com/room/42?x=1');
});

test('hashRouting keeps the fragment', async () => {
  const sent = capture();
  Vaka._reset();
  Vaka.init({ ...base, hashRouting: true });
  Vaka.track('joined');
  await Vaka.captureFeedback({ message: 'ok' });
  await Vaka.flush();
  assert.equal(sent.filter((s) => String(s.body).includes(SECRET)).length, 2);
});

test('captureFeedback goes through beforeSend and is dropped when it returns null', async () => {
  const sent = capture();
  Vaka._reset();
  const seen = [];
  Vaka.init({ ...base, hashRouting: true, beforeSend: (it) => (seen.push(it.type), it.type === 'feedback' ? null : it) });
  assert.equal(await Vaka.captureFeedback({ message: 'dropped' }), undefined);
  assert.deepEqual(seen, ['feedback']);
  assert.equal(sent.length, 0);

  Vaka._reset();
  Vaka.init({ ...base, hashRouting: true, beforeSend: (it) => ({ ...it, url: 'https://redacted/' }) });
  assert.deepEqual(await Vaka.captureFeedback({ message: 'kept' }), { id: 'f1', short_id: 'W-F1' });
  assert.equal(JSON.parse(sent[0].body).url, 'https://redacted/');
});
