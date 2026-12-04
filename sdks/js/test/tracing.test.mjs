import { test } from 'node:test';
import assert from 'node:assert/strict';
import { init, flush, startSpan, captureError, traceId, _reset, _blockingResources } from '../dist/vaka.mjs';

test('startSpan sends a span item with ids and duration', async () => {
  const bodies = [];
  globalThis.fetch = async (_url, req) => {
    bodies.push(JSON.parse(req.body));
    return { status: 202 };
  };
  _reset();
  init({ key: 'vk_test', endpoint: 'https://vaka.example.com', release: '1.0.0' });
  assert.equal(traceId(), undefined);
  const span = startSpan({ name: 'render cart', op: 'ui.render', attributes: { items: 3 } });
  assert.match(span.traceId, /^[0-9a-f]{32}$/);
  assert.match(span.spanId, /^[0-9a-f]{16}$/);
  span.setMeasurement('rows', 3);
  span.end();
  span.end(); // second end is ignored
  captureError(new Error('boom'));
  await flush();
  const items = bodies.flatMap((b) => b.items);
  const spans = items.filter((i) => i.type === 'span');
  assert.equal(spans.length, 1);
  const s = spans[0];
  assert.equal(s.name, 'render cart');
  assert.equal(s.op, 'ui.render');
  assert.equal(s.status, 'ok');
  assert.equal(s.release, '1.0.0');
  assert.equal(s.parent_span_id, undefined);
  assert.ok(s.timestamp >= s.start_timestamp);
  assert.deepEqual(s.attributes, { items: 3 });
  assert.deepEqual(s.measurements, { rows: 3 });
  const err = items.find((i) => i.type === 'error');
  assert.equal(err.trace_id, undefined, 'untraced page: errors carry no trace id');
});

test('render-blocking resources become resource spans without query strings', () => {
  const spans = _blockingResources([
    { name: 'https://cdn.example.com/app.js?v=2', initiatorType: 'script', startTime: 10, responseEnd: 900, duration: 890, renderBlockingStatus: 'blocking', encodedBodySize: 1200 },
    { name: 'https://cdn.example.com/site.css', initiatorType: 'link', startTime: 5, responseEnd: 300, duration: 295, renderBlockingStatus: 'blocking' },
    { name: 'https://cdn.example.com/lazy.js', initiatorType: 'script', startTime: 5, responseEnd: 900, duration: 895, renderBlockingStatus: 'non-blocking' },
    { name: 'https://cdn.example.com/tiny.css', initiatorType: 'link', startTime: 5, responseEnd: 20, duration: 15, renderBlockingStatus: 'blocking' },
  ]);
  assert.deepEqual(spans.map((s) => [s.name, s.op]), [['https://cdn.example.com/app.js', 'resource.script'], ['https://cdn.example.com/site.css', 'resource.css']]);
  assert.equal(spans[0].attributes['resource.render_blocking_status'], 'blocking');
  assert.equal(spans[0].attributes['http.response_content_length'], 1200);
  assert.equal(spans[0].end, 900);
});
