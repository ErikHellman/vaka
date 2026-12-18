import { test } from 'node:test';
import assert from 'node:assert/strict';
import { init, identify, captureError, addBreadcrumb, sessionId, _reset } from '../dist/vaka.mjs';
import { startReplay, stopReplay, replayId, flushReplay, _setRecorder } from '../dist/replay.mjs';

// A stand-in for rrweb's record(): keeps emit so tests can push events, and custom events land in the stream.
function fakeRecorder() {
  const r = { emit: undefined, options: undefined, stopped: false };
  const fn = (o) => {
    r.emit = o.emit;
    r.options = o;
    return () => (r.stopped = true);
  };
  fn.addCustomEvent = (tag, payload) => r.emit({ type: 5, timestamp: Date.now(), data: { tag, payload } });
  fn.mirror = { getId: () => 7 };
  r.fn = fn;
  return r;
}

function mockFetch(calls, status = 202) {
  globalThis.fetch = async (url, req) => {
    calls.push({ url, req });
    return { status };
  };
}

async function body(req) {
  const b = req.body;
  const text = typeof b === 'string' ? b : await new Response(b.stream().pipeThrough(new DecompressionStream('gzip'))).text();
  return JSON.parse(text);
}

const replayCalls = (calls) => calls.filter((c) => c.url.includes('/ingest/v1/replay'));

function setup(calls, status) {
  mockFetch(calls, status);
  _reset();
  const rec = fakeRecorder();
  _setRecorder(rec.fn);
  init({ key: 'vk_test', endpoint: 'https://vaka.example.com', release: '2.0.0' });
  return rec;
}

test('buffers until an error, then uploads the history with the error marker', async () => {
  const calls = [];
  const rec = setup(calls);
  identify('u7');
  startReplay();
  assert.equal(replayId(), sessionId());
  assert.equal(rec.options.maskInputOptions.text, true);
  assert.equal(rec.options.maskInputOptions.hidden, true, 'hidden inputs (CSRF tokens) are masked');
  assert.equal(rec.options.maskInputOptions.password, true);
  assert.equal(rec.options.maskTextSelector, '*');
  assert.match(rec.options.blockSelector, /img/);
  rec.emit({ type: 4, timestamp: 1, data: { href: 'https://shop.test/' } });
  rec.emit({ type: 2, timestamp: 2, data: { node: {} } }, false);
  addBreadcrumb({ category: 'http', message: 'POST /api 500', data: { method: 'POST', url: '/api', status_code: 500 } });
  await new Promise((r) => setTimeout(r, 5));
  assert.equal(replayCalls(calls).length, 0, 'nothing is sent before an error');
  const eid = captureError(new TypeError('boom'));
  await flushReplay();
  const sent = replayCalls(calls);
  assert.equal(sent.length, 1);
  assert.equal(sent[0].url, 'https://vaka.example.com/ingest/v1/replay?key=vk_test');
  const b = await body(sent[0].req);
  assert.equal(b.replay_id, sessionId());
  assert.equal(b.segment, 0);
  assert.equal(b.trigger, 'error');
  assert.equal(b.user_id, 'u7');
  assert.equal(b.release, '2.0.0');
  const tags = b.events.filter((e) => e.type === 5).map((e) => e.data.tag);
  assert.deepEqual(tags, ['vaka.breadcrumb', 'vaka.error']);
  assert.equal(b.events.find((e) => e.data?.tag === 'vaka.error').data.payload.event_id, eid);
  rec.emit({ type: 3, timestamp: 3, data: { source: 2, type: 2, id: 4 } });
  await flushReplay();
  assert.equal((await body(replayCalls(calls)[1].req)).segment, 1, 'keeps recording after the error');
  stopReplay();
  assert.equal(rec.stopped, true);
  assert.equal(replayId(), undefined);
});

test('drops history older than one checkout before the error', async () => {
  const calls = [];
  const rec = setup(calls);
  startReplay();
  rec.emit({ type: 2, timestamp: 1, data: {} }, true);
  rec.emit({ type: 3, timestamp: 2, data: { source: 2 } });
  rec.emit({ type: 2, timestamp: 3, data: {} }, true);
  rec.emit({ type: 2, timestamp: 4, data: {} }, true);
  captureError(new Error('late'));
  await flushReplay();
  const ts = (await body(replayCalls(calls)[0].req)).events.filter((e) => e.type !== 5).map((e) => e.timestamp);
  assert.deepEqual(ts, [3, 4]);
  stopReplay();
});

test('sampled-out sessions record nothing; refused uploads stop recording', async () => {
  const calls = [];
  let rec = setup(calls);
  startReplay({ errorSampleRate: 0 });
  assert.equal(replayId(), undefined);
  assert.equal(rec.emit, undefined);

  rec = setup(calls, 403);
  startReplay({ sessionSampleRate: 1 });
  rec.emit({ type: 2, timestamp: 1, data: {} });
  await flushReplay();
  assert.equal(replayId(), undefined, 'a 403 stops the recorder');
  assert.equal(rec.stopped, true);
});

test('unmask and sensitive fields', () => {
  const calls = [];
  const rec = setup(calls);
  startReplay({ sessionSampleRate: 1 });
  const el = (attrs, unmasked) => ({ getAttribute: (k) => attrs[k] ?? null, id: attrs.id || '', closest: () => (unmasked ? {} : null) });
  assert.equal(rec.options.maskInputFn('hello you', el({ type: 'text' }, false)), '***** ***');
  assert.equal(rec.options.maskInputFn('hello', el({ type: 'text' }, true)), 'hello');
  assert.equal(rec.options.maskInputFn('a@b.se', el({ type: 'email' }, true)), '******');
  assert.equal(rec.options.maskInputFn('4111', el({ type: 'text', autocomplete: 'cc-number' }, true)), '****');
  assert.equal(rec.options.maskTextFn('Total 12', el({}, false)), '***** **');
  assert.equal(rec.options.maskTextFn('Total 12', el({}, true)), 'Total 12');
  stopReplay();
});

test('the page URL in the replay meta event loses its #fragment', async () => {
  const calls = [];
  const rec = setup(calls);
  startReplay({ sessionSampleRate: 1 });
  rec.emit({ type: 4, timestamp: 1, data: { href: 'https://meet.test/room?x=1#key=secret', width: 800 } });
  await flushReplay();
  const b = await body(replayCalls(calls)[0].req);
  const meta = b.events.find((e) => e.type === 4);
  assert.deepEqual(meta.data, { href: 'https://meet.test/room?x=1', width: 800 });
  stopReplay();
});
